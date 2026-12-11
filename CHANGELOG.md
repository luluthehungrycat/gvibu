# Changelog

All notable changes to GVIBU are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added (2026-12-11)
- VIBIX `cp [--] SOURCE DEST` and `cp SOURCE... DIRECTORY`: regular files only; refuses a
  directory source (`-r not specified`), devices (`/dev/zero` would never end) and copying a file onto itself (same `st_dev` and
  `st_ino`; initramfs files, which all have ino 0, are read-only anyway).
- VIBIX `pwd [-L|-P]` (getcwd, syscall 27) and `env [-i] [NAME=VALUE...]` (a name keeps the
  position where it first appears and takes its last value; a COMMAND operand exits 125).
- VIBIX `grep [-i] [-v] [-n] [-c] [--] PATTERN [FILE...]`: literals, `.`, `*`, `^`, `$`;
  `FILE:` prefixes with several files; exit 0/1/2; lines up to 4096 bytes.
- VIBIX `tail [-n N] [FILE...]`: the last N lines from the newest 256 KiB of each input (a
  `brk` window), `==> FILE <==` headers with several files. Review fixes before merge: a
  window cut right after a newline holds whole lines (was a false "exceed 256 KiB" error),
  and a read error no longer leaves bytes of one file in the next file's output.
  Review round 1 (GPT-6.2 Sol), fixed before merge: `cp SOURCE... DIR` will not overwrite a
  later source operand or a name it just created (`cp a/f d/f d` kept `d/f` only after
  losing it); `cp` refuses a non-regular destination (`cp f /dev/null` reported success);
  `tail` exits 1 when the requested lines do not fit its window, also when the window starts
  at a line boundary; the window is emptied at the start of every input (a failed header
  write left bytes behind); `grep` matches by simulating all positions at once
  (O(line × pattern)) instead of backtracking, which stalled on `^a*a*…a*b$`;
  `runtime::brk_buffer` is `unsafe` (a safe caller could rewind the break and alias it);
  `ps` reports a failed write of a process name.
  Review round 2: `cp SOURCE... DIRECTORY` counts a name as just created only when an
  earlier source got as far as opening it (a failed open counts too: VIBIX may have
  created or truncated the file before failing with ENFILE/EMFILE); `cp nope/f b/f d` reported `cannot stat` and then
  skipped `b/f` as "just-created". Guest check in vibix `integration/acceptance.py`.
- VIBIX `ps`: PID, parent, group, state (R/S/Z) and program name of every process, sorted
  by PID, from VIBIX `getprocs` (syscall 38, vibix `claude/proc-list`).
- `runtime::{stat_ident, getcwd, getprocs, brk_buffer}`; `edit` uses `brk_buffer`.
  11 new host tests (50 in all with `cargo test --offline --target x86_64-unknown-linux-gnu --lib`).

### Fixed
- VIBIX `echo` ignored write errors and exited 0 (seen as `echo x > /data/f` on a full
  VBFS disk). `vibix_print`/`vibix_putchar` now record the first stdout error
  (`take_stdout_error`); `echo` reports `echo: write error: <reason>` and exits 1.

### Added
- VIBIX `mv [-i] [-f] [-n] [-v] [--] SOURCE DEST` on the new VIBIX `rename`
  syscall (35), with the host `mv` semantics (DEST is the new name; `-n` keeps
  an existing DEST, `-i` asks on stderr and reads `y`/`yes` from stdin, `-v`
  prints `renamed 'A' -> 'B'`). Unlike the host parser, operands after `--`
  are kept and a third operand is an error (`specs/commands/mv.md`: exactly
  two). `Invalid cross-device link` and `Invalid argument` texts. 4 host tests;
  VIBIX behavior is tested by the VIBIX acceptance run (vibix `claude/vbfs-rename`).
- VIBIX `edit FILE`: a modeless full-screen editor for the raw VIBIX terminal
  (`vibix-lib/src/edit.rs`). Arrows, Home/End, PgUp/PgDn, Backspace/Delete,
  Enter, tabs to 8 columns, horizontal scrolling and a status line (name,
  `[modified]`, line and column, messages); Ctrl-S saves and adds a missing
  final newline, Ctrl-Q quits and warns once about unsaved changes. Text is a
  gap buffer of 256 KiB (the tmpfs file limit) from `brk`; the screen is
  redrawn into a 32 KiB `brk` buffer and written once per batch of keys, on
  the alternate screen; the terminal mode is restored on exit. The size comes
  from `ioctl(TIOCGWINSZ)` (24x80 if that fails). Fails cleanly for
  directories, a missing argument and a non-terminal stdin. 10 host tests.
- Runtime `open_truncate`, `terminal_lflag`/`set_terminal_lflag` (syscalls 25
  and 26), `window_size` (ioctl 34) and `O_WRONLY`/`O_CREAT`/`O_TRUNC`.

### Fixed
- VIBIX flat binary memory layout. The kernel maps the file's pages and one
  4 KiB stack page directly after them. `objcopy -O binary` left `.bss` (the
  8 KiB `ls` name pool) out of the file, so it fell on the stack page and
  partly past it, and `gvibu_rust_entry` alone reserves about 6 KiB of stack,
  so commands wrote their stack over the end of their own image. No wrong
  output had been observed; the overlap follows from the section layout
  (`.bss` at 0x200c400–0x200e618, stack page 0x200d000–0x200e000).
  `vibix.ld` now links `.bss` into the file, and `_start` moves to a 64 KiB
  stack from `brk`, with unmapped memory below it.
- VIBIX `ls [-aF] [PATH...]` (sorted, bytewise; files print their own
  name; several operands get `PATH:` headers; status 2 for an unreadable
  operand), `mkdir DIR...` and `rmdir DIR...` on the new VIBIX syscalls
  getdents (17, continuing), stat (21), mkdir (32) and rmdir (33).
  Names are sorted in a fixed pool (`NameList`, 128 names / 8 KiB) since
  `vibix-lib` has no allocator; overflow is reported, not silent.
- VIBIX `rm [-f] [--] FILE...` in the `vibix-lib` multicall binary, using the
  new VIBIX `unlink` syscall (31). Files can be removed from the writable
  `/tmp` tmpfs; elsewhere VIBIX reports `Read-only file system`, and
  directories `Is a directory`. `-f` ignores missing files.
- Runtime `unlink` and error texts for `ENOTDIR`, `EEXIST`, `EFBIG`, `ENOSPC`.
- VIBIX `cat`, `wc` and `head` in the `vibix-lib` multicall binary, for shell
  pipelines and redirections on VIBIX. They read files or stdin through a new
  runtime `read` that retries `-EAGAIN` (VIBIX's "the call blocked, retry"
  result) and treats 0 as end of file; `write_all` retries `-EAGAIN` too.
  `wc` uses the std GVIBU column layout (`{:>7}` fields).
- Runtime `open_read`, `close` and `error_text` (errno → message).
- 60 Unix commands implemented with specs, Rust, and Python reference
- Cross-platform support: Linux binary, WASM browser demo, Docker image
- Man page generation for all 60 commands (`tooling/generate_manpages.py`)
- Automated command status tracking (`tooling/generate_command_status.py`)
- Shared integration tests in `shared-tests/tests/`
- GitHub Actions CI/CD: parity checks, release builds, WASM deployment, Docker
- Shared VIBIX runtime contract in `vibix-lib/src/runtime.rs` with typed
  errno/sentinel conversion, descriptors, checked writes, and a checked `brk`
  boundary
- Maintained GVIBU/VIBIX integration roadmap with command artifact manifest,
  VIBIT handoff scenarios, and image ownership boundaries

### Changed
- VIBIX `printenv NAME` prints nothing and exits 1 when `NAME` is unset
  (previously an empty line and status 0). The std `printenv` still has the
  old behaviour.
- VIBIX `yes` stops with status 1 when stdout fails instead of spinning (with
  SIGPIPE's default action the kernel ends it with 141 first).
- Fixed stale command status documentation (previously listed only 9 MVP commands)
- Fixed man page generator for aliased commands (e.g. `test`/`[`)
- Fixed WASM demo metadata to reflect actual command count
- Corrected VIBIX inline-assembly wrapper clobber declarations and raw syscall
  numbering for `open`/`close`
- Migrated VIBIX `echo` output to checked runtime writes while preserving its
  flags, successful output, stderr separation, and exit semantics
- Documented image integration as a separate owner from the VIBIX kernel repo;
  VIBIX remains responsible for kernel/ABI smoke targets only
- Preserved the `test`/`[` alias marker through Rust and Python multicall
  dispatch so missing closing brackets return status `1` consistently
- Corrected Rust `du` diagnostics to stderr, accepted squeeze-only `tr`, and
  rejected invalid `uptime` operands
- Added `rev` and `expand` in Python and Rust with specs and shared parity cases
- Updated parity tooling for legacy case schemas and both command registries
- Hardened archive copies against same-file, destination-symlink, and recursive self-copy data loss; preserved dangling symlinks
- Corrected grep stdin/dash parsing, recursive match status, and `--` operand handling
- 2026-12-07: `vibix-lib` builds as an rlib only and installs its
  `#[panic_handler]` through the default `panic-handler` feature. A `no_std`
  VIBIX program can now depend on the runtime with `default-features = false`
  and keep its own panic handler (checked with a scratch consumer crate built
  for `x86_64-unknown-none`). Dropped the unused staticlib output, which forced
  a panic handler on every consumer. `make -C vibix-lib elf` still builds the
  multicall ELF; host tests: `cargo test --offline --target
  x86_64-unknown-linux-gnu --lib` (11 passed)
- Preserved date input time and returned ordinary errors for overflowing relative dates
- Aligned Python and Rust `ls` feature flags and `rm` interactive/root-protection behavior

### Verification
- Full offline Rust suite: 350 unit, 278 CLI, and 35 fuzz tests passed
- Full Python suite: 416 passed
- Shared `vibix-lib`: offline bare-metal build and 11 runtime tests passed;
  flat image entry is `0x2000000` with aligned stack setup
- Cross-implementation parity: 297 of 297 cases passed
- Command status generator reports all 60 commands complete
- `git diff --check` passes

## [0.1.0] — 2026-06-22

### Added
- Initial MVP with 9 core commands: true, false, echo, pwd, basename, dirname, cat, head, wc
- Rust multicall binary dispatch
- Python reference implementation for parity testing
- Docker and QEMU deployment support
- Basic test suite
- VIBIX flat binary userspace support (8 commands ported)

### Commands added (in build-up order)
- Phase 1 (9 MVP): true, false, echo, pwd, basename, dirname, cat, head, wc
- Phase 2: yes, printenv, sleep, touch, seq, which, uname, env, whoami, link, unlink, tee, mkdir, rmdir
- Phase 3: hostname, logname, readlink, realpath, uniq, uptime, id, who, kill, cut, tr, mv, rm, ln, chmod, chown, sort, test
- Phase 4: grep, ls, tail, tac, fold, comm, join, nl, shuf, sum, cp, printf, date, expr, split, du, df
