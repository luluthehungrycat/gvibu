//! VIBIX `cp`, `pwd`, `env`, `grep`, `tail` and `ps`.
//!
//! Like the other VIBIX commands these use no allocator: lines and paths
//! live in fixed stack buffers, and `tail` keeps its window in memory from
//! `brk`. The pure parts (pattern matching, line windows, path joining,
//! process records) are host-tested below.

use crate::runtime::{self, Fd, SysError};
use crate::{for_each_input, parse_count, print_padded, report_error, vibix_eprint, vibix_print, CHUNK};

/// Format `value` in decimal into `buf`.
fn decimal(value: usize, buf: &mut [u8; 20]) -> &[u8] {
    let mut at = buf.len();
    let mut rest = value;
    loop {
        at -= 1;
        buf[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            return &buf[at..];
        }
    }
}

// ── pwd ──────────────────────────────────────────────────────────────────────

/// `pwd [-L|-P]` — print the working directory. VIBIX has no symbolic links,
/// so the logical and physical directory are the same.
pub fn cmd_pwd(args: &[&str]) -> i32 {
    for arg in args {
        if *arg != "-L" && *arg != "-P" {
            vibix_eprint(if arg.starts_with('-') { "pwd: invalid option\n" } else { "pwd: too many arguments\n" });
            return 1;
        }
    }
    let mut buf = [0u8; 256];
    let result = runtime::getcwd(&mut buf).and_then(|cwd| {
        runtime::write_stdout(cwd)?;
        runtime::write_stdout(b"\n")
    });
    match result {
        Ok(()) => 0,
        Err(error) => {
            report_error("pwd", "write error", error);
            1
        }
    }
}

// ── env ──────────────────────────────────────────────────────────────────────

/// Name part of a `NAME=value` entry.
fn env_key(entry: &str) -> &str {
    entry.split_once('=').map_or(entry, |(key, _)| key)
}

/// The environment `env` prints, as if each `NAME=value` in `assignments`
/// were set in turn on `inherited`: a name keeps the position where it first
/// appears and takes the value of its last assignment.
pub fn env_entries<'a>(inherited: &[&'a str], assignments: &[&'a str], mut each: impl FnMut(&'a str)) {
    let last_for = |key: &str| assignments.iter().rev().find(|a| env_key(a) == key).copied();
    for entry in inherited {
        each(last_for(env_key(entry)).unwrap_or(entry));
    }
    for (index, entry) in assignments.iter().enumerate() {
        let key = env_key(entry);
        let inherited_key = inherited.iter().any(|e| env_key(e) == key);
        let earlier = assignments[..index].iter().any(|a| env_key(a) == key);
        if !inherited_key && !earlier {
            each(last_for(key).unwrap_or(entry));
        }
    }
}

/// `env [-i] [NAME=VALUE...]` — print the environment with the assignments
/// applied. Running a COMMAND in the changed environment is not supported
/// (exit 125), since the shell already does `NAME=value` lookups itself.
pub fn cmd_env(args: &[&str], inherited: &[&str]) -> i32 {
    let mut rest = args;
    let mut clear = false;
    while let Some(&arg) = rest.first() {
        match arg {
            "-i" | "-" => clear = true,
            "--" => {
                rest = &rest[1..];
                break;
            }
            _ if arg.starts_with('-') => {
                vibix_eprint("env: invalid option: ");
                vibix_eprint(arg);
                vibix_eprint("\n");
                return 125;
            }
            _ => break,
        }
        rest = &rest[1..];
    }
    if let Some(command) = rest.iter().find(|a| !a.contains('=')) {
        vibix_eprint("env: '");
        vibix_eprint(command);
        vibix_eprint("': running a command is not supported\n");
        return 125;
    }
    let base: &[&str] = if clear { &[] } else { inherited };
    env_entries(base, rest, |entry| {
        vibix_print(entry);
        vibix_print("\n");
    });
    match crate::take_stdout_error() {
        None => 0,
        Some(error) => {
            report_error("env", "write error", error);
            1
        }
    }
}

// ── cp ───────────────────────────────────────────────────────────────────────

/// `dir/name`, where `name` is the last component of `source`, in `buf`.
/// None if it does not fit in a VIBIX path (255 bytes).
pub fn join_into<'a>(dir: &str, source: &str, buf: &'a mut [u8; 256]) -> Option<&'a str> {
    let name = source.trim_end_matches('/').rsplit('/').next().unwrap_or(source);
    let dir = dir.trim_end_matches('/');
    let total = dir.len() + 1 + name.len();
    if total >= buf.len() {
        return None;
    }
    buf[..dir.len()].copy_from_slice(dir.as_bytes());
    buf[dir.len()] = b'/';
    buf[dir.len() + 1..total].copy_from_slice(name.as_bytes());
    core::str::from_utf8(&buf[..total]).ok()
}

fn cp_complain(parts: &[&str]) -> i32 {
    vibix_eprint("cp: ");
    for part in parts {
        vibix_eprint(part);
    }
    vibix_eprint("\n");
    1
}

/// Copy the regular file `source` to `dest`, which is created or truncated.
fn copy_file(source: &str, dest: &str) -> i32 {
    let (src_dev, src_ino, src_mode) = match runtime::stat_ident(source) {
        Ok(ident) => ident,
        Err(error) => return cp_complain(&["cannot stat '", source, "': ", runtime::error_text(error)]),
    };
    match src_mode & runtime::S_IFMT {
        runtime::S_IFREG => {}
        runtime::S_IFDIR => return cp_complain(&["-r not specified; omitting directory '", source, "'"]),
        // A device such as /dev/zero would never reach end of file.
        _ => return cp_complain(&["'", source, "' is not a regular file"]),
    }
    // Truncating dest would empty the source too. Initramfs files all report
    // ino 0, but they are read-only, so opening one for writing fails anyway.
    if let Ok((dev, ino, _)) = runtime::stat_ident(dest) {
        if (dev, ino) == (src_dev, src_ino) && ino != 0 {
            return cp_complain(&["'", source, "' and '", dest, "' are the same file"]);
        }
    }
    let input = match runtime::open_read(source) {
        Ok(fd) => fd,
        Err(error) => return cp_complain(&["cannot open '", source, "': ", runtime::error_text(error)]),
    };
    let output = match runtime::open_truncate(dest) {
        Ok(fd) => fd,
        Err(error) => {
            runtime::close(input);
            return cp_complain(&["cannot create '", dest, "': ", runtime::error_text(error)]);
        }
    };
    let mut buf = [0u8; 4096];
    let status = loop {
        match runtime::read(input, &mut buf) {
            Ok(0) => break 0,
            Ok(count) => {
                if let Err(error) = runtime::write_all(output, &buf[..count]) {
                    break cp_complain(&["error writing '", dest, "': ", runtime::error_text(error)]);
                }
            }
            Err(error) => break cp_complain(&["error reading '", source, "': ", runtime::error_text(error)]),
        }
    };
    runtime::close(input);
    runtime::close(output);
    status
}

/// `cp [--] SOURCE DEST` or `cp [--] SOURCE... DIRECTORY` — copy regular
/// files. A DEST that is a directory receives `DEST/<name of SOURCE>`.
/// No options: directories (`-r`), modes and links are not copied.
pub fn cmd_cp(args: &[&str]) -> i32 {
    let mut operands = args;
    if let Some(&first) = operands.first() {
        if first == "--" {
            operands = &operands[1..];
        } else if first.starts_with('-') && first.len() > 1 {
            return cp_complain(&["invalid option: ", first]);
        }
    }
    let (sources, target) = match operands {
        [] => return cp_complain(&["missing file operand"]),
        [only] => return cp_complain(&["missing destination file operand after '", only, "'"]),
        [sources @ .., target] => (sources, *target),
    };
    let target_is_dir = matches!(runtime::stat_mode(target), Ok(mode) if mode & runtime::S_IFMT == runtime::S_IFDIR);
    if !target_is_dir {
        if sources.len() > 1 {
            return cp_complain(&["target '", target, "' is not a directory"]);
        }
        return copy_file(sources[0], target);
    }
    let mut status = 0;
    for source in sources {
        let mut buf = [0u8; 256];
        status |= match join_into(target, source, &mut buf) {
            Some(dest) => copy_file(source, dest),
            None => cp_complain(&["'", target, "/", source, "': File name too long"]),
        };
    }
    status
}

// ── grep ─────────────────────────────────────────────────────────────────────

/// Longest line `grep` handles, newline excluded.
pub const LINE_MAX: usize = 4096;
/// Longest pattern; bounds the matcher's recursion (one level per `*`).
pub const PATTERN_MAX: usize = 256;

fn same(a: u8, b: u8, icase: bool) -> bool {
    a == b || (icase && a.eq_ignore_ascii_case(&b))
}

/// Match `re` at the start of `text`.
fn match_here(mut re: &[u8], mut text: &[u8], icase: bool) -> bool {
    loop {
        match re {
            [] => return true,
            [c, b'*', rest @ ..] => return match_star(*c, rest, text, icase),
            [b'$'] => return text.is_empty(),
            [c, rest @ ..] => match text {
                [t, more @ ..] if *c == b'.' || same(*c, *t, icase) => {
                    re = rest;
                    text = more;
                }
                _ => return false,
            },
        }
    }
}

/// Match `c*` followed by `re` at the start of `text` (shortest first).
fn match_star(c: u8, re: &[u8], mut text: &[u8], icase: bool) -> bool {
    loop {
        if match_here(re, text, icase) {
            return true;
        }
        match text {
            [t, more @ ..] if c == b'.' || same(c, *t, icase) => text = more,
            _ => return false,
        }
    }
}

/// Whether `line` contains a match for `pattern`, a basic regular
/// expression limited to literal bytes, `.`, `*`, and the anchors `^` and
/// `$` (no brackets, groups or escapes).
pub fn grep_match(pattern: &[u8], line: &[u8], icase: bool) -> bool {
    if let [b'^', rest @ ..] = pattern {
        return match_here(rest, line, icase);
    }
    let mut text = line;
    loop {
        if match_here(pattern, text, icase) {
            return true;
        }
        match text {
            [_, more @ ..] => text = more,
            [] => return false,
        }
    }
}

/// `grep` options.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct GrepArgs<'a> {
    pub ignore_case: bool,
    pub invert: bool,
    pub line_numbers: bool,
    pub count: bool,
    pub pattern: &'a str,
    pub files: &'a [&'a str],
}

/// Parse `grep [-i] [-v] [-n] [-c] [--] PATTERN [FILE...]` (flags may be
/// combined, as in `-in`). Err is the message for stderr.
pub fn parse_grep_args<'a>(args: &'a [&'a str]) -> Result<GrepArgs<'a>, &'static str> {
    let mut parsed = GrepArgs::default();
    let mut index = 0;
    while let Some(&arg) = args.get(index) {
        if arg == "--" {
            index += 1;
            break;
        }
        if !arg.starts_with('-') || arg.len() == 1 {
            break;
        }
        for flag in arg[1..].bytes() {
            match flag {
                b'i' => parsed.ignore_case = true,
                b'v' => parsed.invert = true,
                b'n' => parsed.line_numbers = true,
                b'c' => parsed.count = true,
                _ => return Err("grep: invalid option\n"),
            }
        }
        index += 1;
    }
    let Some(&pattern) = args.get(index) else { return Err("grep: missing pattern\n") };
    if pattern.len() > PATTERN_MAX {
        return Err("grep: pattern too long\n");
    }
    parsed.pattern = pattern;
    parsed.files = &args[index + 1..];
    Ok(parsed)
}

/// Splits a byte stream into lines of at most `LINE_MAX` bytes.
pub struct LineReader {
    line: [u8; LINE_MAX],
    len: usize,
}

impl LineReader {
    pub fn new() -> Self {
        LineReader { line: [0; LINE_MAX], len: 0 }
    }

    /// Hand each complete line in `chunk` (newline stripped) to `each`.
    /// Fails with `EINVAL` on a line longer than `LINE_MAX`.
    pub fn feed<F>(&mut self, chunk: &[u8], mut each: F) -> Result<(), SysError>
    where
        F: FnMut(&[u8]) -> Result<(), SysError>,
    {
        for &byte in chunk {
            if byte == b'\n' {
                each(&self.line[..self.len])?;
                self.len = 0;
            } else if self.len == LINE_MAX {
                return Err(SysError::Errno(runtime::EINVAL));
            } else {
                self.line[self.len] = byte;
                self.len += 1;
            }
        }
        Ok(())
    }

    /// Hand a final line without a newline to `each`.
    pub fn finish<F>(&mut self, mut each: F) -> Result<(), SysError>
    where
        F: FnMut(&[u8]) -> Result<(), SysError>,
    {
        if self.len > 0 {
            let len = core::mem::take(&mut self.len);
            each(&self.line[..len])?;
        }
        Ok(())
    }
}

/// `grep [-i] [-v] [-n] [-c] [--] PATTERN [FILE...]` — print the lines that
/// match PATTERN (see `grep_match`). With several files each line is
/// prefixed by `FILE:`. Exit 0 if a line was selected, 1 if none, 2 on an
/// error (including a line longer than 4096 bytes).
pub fn cmd_grep(args: &[&str]) -> i32 {
    let parsed = match parse_grep_args(args) {
        Ok(parsed) => parsed,
        Err(message) => {
            vibix_eprint(message);
            return 2;
        }
    };
    let pattern = parsed.pattern.as_bytes();
    let prefix_names = parsed.files.len() > 1;
    let mut selected_any = false;
    let mut reader = LineReader::new();
    let failed = for_each_input("grep", parsed.files, |fd, name| {
        let mut number = 0usize;
        let mut selected = 0usize;
        let mut on_line = |line: &[u8]| -> Result<(), SysError> {
            number += 1;
            if grep_match(pattern, line, parsed.ignore_case) == parsed.invert {
                return Ok(());
            }
            selected += 1;
            if parsed.count {
                return Ok(());
            }
            if prefix_names {
                runtime::write_stdout(name.as_bytes())?;
                runtime::write_stdout(b":")?;
            }
            if parsed.line_numbers {
                let mut digits = [0u8; 20];
                runtime::write_stdout(decimal(number, &mut digits))?;
                runtime::write_stdout(b":")?;
            }
            runtime::write_stdout(line)?;
            runtime::write_stdout(b"\n")
        };
        let mut buf = [0u8; CHUNK];
        let result = loop {
            match runtime::read(fd, &mut buf) {
                Ok(0) => break reader.finish(&mut on_line),
                Ok(count) => {
                    if let Err(error) = reader.feed(&buf[..count], &mut on_line) {
                        break Err(error);
                    }
                }
                Err(error) => break Err(error),
            }
        };
        reader.len = 0;
        selected_any |= selected > 0;
        result?;
        if parsed.count {
            if prefix_names {
                runtime::write_stdout(name.as_bytes())?;
                runtime::write_stdout(b":")?;
            }
            let mut digits = [0u8; 20];
            runtime::write_stdout(decimal(selected, &mut digits))?;
            runtime::write_stdout(b"\n")?;
        }
        Ok(())
    });
    if failed != 0 {
        2
    } else if selected_any {
        0
    } else {
        1
    }
}

// ── tail ─────────────────────────────────────────────────────────────────────

/// Bytes of input `tail` keeps: the VIBIX tmpfs file limit.
pub const TAIL_WINDOW: usize = 256 * 1024;

/// Index in `data` where its last `lines` lines start, or None if all of
/// `data` lies within them. A final newline ends the last line rather than
/// starting an empty one.
pub fn last_lines_start(data: &[u8], lines: usize) -> Option<usize> {
    if lines == 0 {
        return Some(data.len());
    }
    let end = if data.last() == Some(&b'\n') { data.len() - 1 } else { data.len() };
    let mut seen = 0;
    for index in (0..end).rev() {
        if data[index] == b'\n' {
            seen += 1;
            if seen == lines {
                return Some(index + 1);
            }
        }
    }
    None
}

/// The newest `window.len()` bytes of a stream.
pub struct TailWindow<'a> {
    window: &'a mut [u8],
    next: usize,
    full: bool,
    /// The newest byte pushed out of the window, if any was.
    last_dropped: Option<u8>,
}

/// What `TailWindow::take` kept of a stream.
#[derive(Debug, Eq, PartialEq)]
pub struct Kept<'a> {
    /// The newest bytes, oldest first.
    pub bytes: &'a [u8],
    /// Older input was dropped and `bytes` starts in the middle of a line.
    pub cut_line: bool,
}

impl<'a> TailWindow<'a> {
    pub fn new(window: &'a mut [u8]) -> Self {
        TailWindow { window, next: 0, full: false, last_dropped: None }
    }

    pub fn feed(&mut self, mut chunk: &[u8]) {
        let size = self.window.len();
        while !chunk.is_empty() {
            let take = core::cmp::min(chunk.len(), size - self.next);
            if self.full {
                // Bytes next..next+take are the oldest; the last of them is
                // the newest byte dropped by this write.
                self.last_dropped = Some(self.window[self.next + take - 1]);
            }
            self.window[self.next..self.next + take].copy_from_slice(&chunk[..take]);
            self.next += take;
            chunk = &chunk[take..];
            if self.next == size {
                self.next = 0;
                self.full = true;
            }
        }
    }

    /// The kept bytes and whether they start mid-line. Resets the window
    /// for the next input.
    pub fn take(&mut self) -> Kept<'_> {
        let cut_line = matches!(self.last_dropped, Some(byte) if byte != b'\n');
        let next = core::mem::take(&mut self.next);
        let bytes = if core::mem::take(&mut self.full) {
            self.window.rotate_left(next);
            &self.window[..]
        } else {
            &self.window[..next]
        };
        self.last_dropped = None;
        Kept { bytes, cut_line }
    }
}

/// `tail [-n N] [FILE...]` — print the last N lines (default 10). Input is
/// read to the end, so `yes | tail` does not finish. Lines that do not fit
/// in the newest 256 KiB of input are an error.
pub fn cmd_tail(args: &[&str]) -> i32 {
    let mut count = 10;
    let mut rest = args;
    if let Some(&first) = rest.first() {
        let value = if first == "-n" {
            let value = rest.get(1).copied();
            rest = rest.get(2..).unwrap_or(&[]);
            Some(value)
        } else if let Some(value) = first.strip_prefix("-n") {
            rest = &rest[1..];
            Some(Some(value))
        } else if first == "--" {
            rest = &rest[1..];
            None
        } else if first.starts_with('-') && first.len() > 1 {
            vibix_eprint("tail: invalid option\n");
            return 1;
        } else {
            None
        };
        if let Some(value) = value {
            match value.and_then(parse_count) {
                Some(parsed) => count = parsed,
                None => {
                    vibix_eprint("tail: invalid number of lines\n");
                    return 1;
                }
            }
        }
    }
    let Some(memory) = runtime::brk_buffer(TAIL_WINDOW) else {
        vibix_eprint("tail: out of memory\n");
        return 1;
    };
    let mut window = TailWindow::new(memory);
    let headers = rest.len() > 1;
    let mut first_file = true;
    for_each_input("tail", rest, |fd: Fd, name| {
        let mut buf = [0u8; CHUNK];
        loop {
            let read = match runtime::read(fd, &mut buf) {
                Ok(read) => read,
                Err(error) => {
                    // Forget this input so the next one starts empty.
                    window.take();
                    return Err(error);
                }
            };
            if read == 0 {
                break;
            }
            window.feed(&buf[..read]);
        }
        if headers {
            runtime::write_stdout(if first_file { b"==> " } else { b"\n==> " })?;
            runtime::write_stdout(name.as_bytes())?;
            runtime::write_stdout(b" <==\n")?;
            first_file = false;
        }
        let kept = window.take();
        let start = match last_lines_start(kept.bytes, count) {
            Some(start) => start,
            None if kept.cut_line => {
                vibix_eprint("tail: ");
                vibix_eprint(name);
                vibix_eprint(": last lines exceed 256 KiB\n");
                return Ok(());
            }
            None => 0,
        };
        runtime::write_stdout(&kept.bytes[start..])
    })
}

// ── ps ───────────────────────────────────────────────────────────────────────

/// One process as `getprocs` (syscall 38) describes it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProcInfo<'a> {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: u32,
    pub state: u32,
    pub name: &'a [u8],
}

impl<'a> ProcInfo<'a> {
    /// Decode one 48-byte record.
    pub fn parse(record: &'a [u8]) -> Self {
        let word = |at: usize| u32::from_le_bytes([record[at], record[at + 1], record[at + 2], record[at + 3]]);
        let name = &record[16..runtime::PROC_RECORD_SIZE];
        let len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        ProcInfo { pid: word(0), ppid: word(4), pgid: word(8), state: word(12), name: &name[..len] }
    }

    /// `R` (ready or running), `S` (blocked), `Z` (exited, not yet reaped).
    pub fn state_letter(&self) -> u8 {
        match self.state {
            0 | 1 => b'R',
            2 => b'S',
            3 => b'Z',
            _ => b'?',
        }
    }
}

/// Most processes `ps` shows; the kernel table holds 64.
const PS_MAX: usize = 128;

/// `ps` — list every process: PID, parent, process group, state and
/// program name, by PID. The kernel's idle task is PID 2.
pub fn cmd_ps(args: &[&str]) -> i32 {
    if let Some(arg) = args.first() {
        vibix_eprint("ps: no options or operands are supported: ");
        vibix_eprint(arg);
        vibix_eprint("\n");
        return 1;
    }
    let mut records = [0u8; PS_MAX * runtime::PROC_RECORD_SIZE];
    let total = match runtime::getprocs(&mut records) {
        Ok(total) => total,
        Err(error) => {
            report_error("ps", "getprocs", error);
            return 1;
        }
    };
    let shown = core::cmp::min(total, PS_MAX);
    let mut order = [0usize; PS_MAX];
    for (index, slot) in order.iter_mut().enumerate().take(shown) {
        *slot = index;
    }
    let info = |index: usize| ProcInfo::parse(&records[index * runtime::PROC_RECORD_SIZE..]);
    order[..shown].sort_unstable_by_key(|&index| info(index).pid);
    vibix_print("  PID  PPID  PGID S COMMAND\n");
    for &index in &order[..shown] {
        let proc = info(index);
        print_padded(proc.pid as usize, 5);
        vibix_print(" ");
        print_padded(proc.ppid as usize, 5);
        vibix_print(" ");
        print_padded(proc.pgid as usize, 5);
        vibix_print(" ");
        crate::vibix_putchar(proc.state_letter());
        vibix_print(" ");
        let _ = runtime::write_stdout(proc.name);
        vibix_print("\n");
    }
    if let Some(error) = crate::take_stdout_error() {
        report_error("ps", "write error", error);
        return 1;
    }
    if total > shown {
        vibix_eprint("ps: process list truncated\n");
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    #[test]
    fn matcher_handles_literals_dot_star_and_anchors() {
        assert!(grep_match(b"needle", b"a needle here", false));
        assert!(!grep_match(b"needle", b"a needl here", false));
        assert!(grep_match(b"n..dle", b"noodle needle", false));
        assert!(grep_match(b"^ab*c$", b"abbbc", false));
        assert!(grep_match(b"^ab*c$", b"ac", false));
        assert!(!grep_match(b"^ab*c$", b"xac", false));
        assert!(grep_match(b"end$", b"the end", false));
        assert!(!grep_match(b"end$", b"the end.", false));
        assert!(grep_match(b"", b"", false));
        assert!(grep_match(b"^$", b"", false));
        assert!(!grep_match(b"^$", b"x", false));
        assert!(grep_match(b".*", b"anything", false));
        assert!(grep_match(b"HELLO", b"say hello", true));
        assert!(!grep_match(b"HELLO", b"say hello", false));
    }

    #[test]
    fn grep_flags_combine_and_double_dash_ends_options() {
        let args = ["-in", "x", "a", "b"];
        let parsed = parse_grep_args(&args).unwrap();
        assert!(parsed.ignore_case && parsed.line_numbers && !parsed.invert);
        assert_eq!((parsed.pattern, parsed.files), ("x", &args[2..]));
        let args = ["--", "-v"];
        assert_eq!(parse_grep_args(&args).unwrap().pattern, "-v");
        assert!(parse_grep_args(&["-q", "x"]).is_err());
        assert!(parse_grep_args(&["-v"]).is_err());
    }

    #[test]
    fn line_reader_splits_across_chunks_and_flushes_last_line() {
        let mut reader = LineReader::new();
        let mut lines: Vec<Vec<u8>> = Vec::new();
        let mut push = |line: &[u8]| {
            lines.push(line.to_vec());
            Ok(())
        };
        reader.feed(b"one\ntw", &mut push).unwrap();
        reader.feed(b"o\n\nthree", &mut push).unwrap();
        reader.finish(&mut push).unwrap();
        assert_eq!(lines, [b"one".to_vec(), b"two".to_vec(), b"".to_vec(), b"three".to_vec()]);
        let long = [b'x'; LINE_MAX + 1];
        assert!(LineReader::new().feed(&long, |_| Ok(())).is_err());
    }

    #[test]
    fn last_lines_ignore_the_final_newline() {
        assert_eq!(last_lines_start(b"a\nb\nc\n", 2), Some(2));
        assert_eq!(last_lines_start(b"a\nb\nc", 1), Some(4));
        assert_eq!(last_lines_start(b"a\nb\n", 5), None);
        assert_eq!(last_lines_start(b"a\nb\n", 0), Some(4));
        assert_eq!(last_lines_start(b"", 3), None);
    }

    #[test]
    fn tail_window_keeps_the_newest_bytes_in_order() {
        let kept = |bytes: &'static [u8], cut_line| Kept { bytes, cut_line };
        let mut memory = [0u8; 8];
        let mut window = TailWindow::new(&mut memory);
        window.feed(b"abc");
        assert_eq!(window.take(), kept(b"abc", false));
        window.feed(b"0123456");
        window.feed(b"789ab");
        assert_eq!(window.take(), kept(b"456789ab", true));
        window.feed(b"01234567");
        assert_eq!(window.take(), kept(b"01234567", false));
        window.feed(b"0123456789abcdefghij");
        assert_eq!(window.take(), kept(b"cdefghij", true));
    }

    #[test]
    fn tail_window_cut_after_a_newline_keeps_whole_lines() {
        // Review case: window of 4, "ab\nc\nd\n" keeps "c\nd\n", which is
        // exactly the last two lines, not a cut line.
        let mut memory = [0u8; 4];
        let mut window = TailWindow::new(&mut memory);
        window.feed(b"ab\nc\nd\n");
        let kept = window.take();
        assert_eq!(kept, Kept { bytes: b"c\nd\n", cut_line: false });
        assert_eq!(last_lines_start(kept.bytes, 2), None);
        window.feed(b"ab");
        window.feed(b"cdef");
        assert!(window.take().cut_line);
    }

    #[test]
    fn env_assignments_replace_in_place_and_append_new_names() {
        let mut out: Vec<&str> = Vec::new();
        env_entries(&["A=1", "B=2"], &["B=3", "C=4", "C=5"], |e| out.push(e));
        assert_eq!(out, ["A=1", "B=3", "C=5"]);
        out.clear();
        env_entries(&[], &["A=1", "B=2", "A=3"], |e| out.push(e));
        assert_eq!(out, ["A=3", "B=2"]);
    }

    #[test]
    fn cp_joins_the_source_name_onto_a_directory() {
        let mut buf = [0u8; 256];
        assert_eq!(join_into("/tmp/", "/data/notes.txt", &mut buf), Some("/tmp/notes.txt"));
        assert_eq!(join_into("d", "f", &mut buf), Some("d/f"));
        let long = "x".repeat(300);
        assert_eq!(join_into("/tmp", &long, &mut buf), None);
    }

    #[test]
    fn proc_records_decode() {
        let mut record = [0u8; 48];
        record[0] = 7;
        record[4] = 3;
        record[8] = 7;
        record[12] = 2;
        record[16..19].copy_from_slice(b"cat");
        let info = ProcInfo::parse(&record);
        assert_eq!((info.pid, info.ppid, info.pgid, info.name), (7, 3, 7, &b"cat"[..]));
        assert_eq!(info.state_letter(), b'S');
    }
}
