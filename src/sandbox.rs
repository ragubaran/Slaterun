//! Process sandboxing for `shell`, functions, script participants and MCP servers.
//!
//! Three layers:
//! 1. **Environment scrubbing (all platforms):** child processes start with a cleared environment
//!    plus a safe baseline (`PATH`, `HOME`, `TMPDIR`, locale/terminal vars) and any variable names
//!    explicitly listed in `sandbox.env`. Provider API keys never leak by default.
//! 2. **macOS Seatbelt (`sandbox-exec`):** restricts filesystem writes (`workspace-write` or
//!    `read-only`) and outbound network (`deny` or `allow`).
//! 3. **Linux Landlock + seccomp-bpf (`pre_exec`):** restricts filesystem writes via Landlock
//!    (ABI v1+) and blocks `AF_INET`/`AF_INET6` sockets via seccomp when `net: deny`.

use crate::config::{SandboxCfg, SandboxFs, SandboxNet};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tokio::process::Command;

/// The run log (`--db` plus its `-wal` and `-shm` files), which agents must not be able to rewrite.
static RUN_LOG: OnceLock<Vec<PathBuf>> = OnceLock::new();

/// Registers the run log as off-limits to sandboxed commands (Seatbelt deny rule) and to `write_file`.
pub fn protect_run_log(db: &Path) {
    let abs = if db.is_absolute() { db.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(db) };
    let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else { return };
    let base = parent.canonicalize().unwrap_or_else(|_| parent.to_path_buf()).join(name);
    let mut paths = vec![base.clone()];
    for suffix in ["-wal", "-shm"] {
        let mut p = base.clone().into_os_string();
        p.push(suffix);
        paths.push(p.into());
    }
    let _ = RUN_LOG.set(paths);
}

/// Whether `path` is the run log. Compares file identity (device and inode) as well as names, because path strings
/// differ for one file: macOS volumes are case-insensitive (`realpath` keeps the case it was given) and a hard
/// link is a second name for the same inode.
pub fn is_run_log(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Some(log) = RUN_LOG.get() else { return false };
    let id = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    let target = id(path);
    log.iter().any(|p| p.as_os_str().eq_ignore_ascii_case(path.as_os_str()) || (target.is_some() && id(p) == target))
}

/// True when the run log sits inside a directory that `sb` lets sandboxed commands write. On Linux, Landlock
/// cannot carve a file out of a writable directory, so a `shell` tool could rewrite the log there.
pub fn run_log_exposed(cwd: &Path, sb: &SandboxCfg) -> bool {
    let (Some(log), Ok(roots)) = (RUN_LOG.get().and_then(|v| v.first()), writable_roots(cwd, sb)) else { return false };
    roots.iter().any(|r| log.starts_with(r))
}

/// Safe baseline environment variables forwarded to child processes.
const SAFE_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "LANG",
    "TMPDIR",
    "TEMP",
    "TMP",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "SYSTEMROOT",
];

/// Builds a `tokio::process::Command` configured with environment scrubbing and the active OS sandbox.
pub fn command(program: &str, args: &[String], cwd: &Path, sb: &SandboxCfg) -> io::Result<Command> {
    let mut cmd = build_os_command(program, args, cwd, sb)?;
    cmd.current_dir(cwd);
    apply_env(&mut cmd, sb);
    Ok(cmd)
}

fn apply_env(cmd: &mut Command, sb: &SandboxCfg) {
    cmd.env_clear();
    for (k, v) in std::env::vars_os() {
        let Some(name) = k.to_str() else { continue };
        let baseline = SAFE_ENV.contains(&name) || name.starts_with("LC_");
        let allowed = sb.env.iter().any(|e| e == name);
        if baseline || allowed {
            cmd.env(k, v);
        }
    }
}

/// Resolves canonical writable directories/paths for `WorkspaceWrite` or `ReadOnly`.
pub fn writable_roots(cwd: &Path, sb: &SandboxCfg) -> io::Result<Vec<PathBuf>> {
    let root = cwd.canonicalize()?;
    let mut paths = BTreeSet::new();
    if sb.fs == SandboxFs::WorkspaceWrite {
        paths.insert(root.clone());
        for candidate in [PathBuf::from("/tmp"), PathBuf::from("/var/tmp"), std::env::temp_dir()] {
            if let Ok(canon) = candidate.canonicalize() {
                paths.insert(canon);
            }
        }
    }
    for extra in &sb.writable {
        let joined = if extra.is_absolute() { extra.clone() } else { root.join(extra) };
        paths.insert(canonicalize_existing_prefix(&joined)?);
    }
    Ok(paths.into_iter().collect())
}

fn canonicalize_existing_prefix(path: &Path) -> io::Result<PathBuf> {
    let mut cur = path;
    loop {
        if cur.exists() {
            let resolved = cur.canonicalize()?;
            let tail = path.strip_prefix(cur).expect("cur is a prefix of path");
            return Ok(if tail.as_os_str().is_empty() { resolved } else { resolved.join(tail) });
        }
        cur = cur.parent().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no existing ancestor"))?;
    }
}

/// Quotes a filesystem path for a macOS Seatbelt SBPL string literal.
pub fn sbpl_quote(path: &Path) -> io::Result<String> {
    let s = path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "sandbox path is not valid UTF-8"))?;
    if s.chars().any(|c| matches!(c, '\0' | '\n' | '\r')) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "sandbox path contains control characters"));
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        if matches!(ch, '\\' | '"') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    Ok(out)
}

/// Generates a macOS Seatbelt (`.sb`) profile for `sb` rooted at `cwd`.
pub fn seatbelt_profile(cwd: &Path, sb: &SandboxCfg) -> io::Result<String> {
    seatbelt_profile_for(cwd, sb, RUN_LOG.get().map(Vec::as_slice).unwrap_or_default())
}

/// Like `seatbelt_profile`, with `protected` paths denied for writing after every allow rule (later rules win).
pub fn seatbelt_profile_for(cwd: &Path, sb: &SandboxCfg, protected: &[PathBuf]) -> io::Result<String> {
    let mut p = String::from(
        "(version 1)\n\
         (deny default)\n\
         (allow process*)\n\
         (allow signal (target same-sandbox))\n\
         (allow sysctl-read)\n\
         (allow mach-lookup)\n\
         (allow ipc-posix-shm*)\n\
         (allow pseudo-tty)\n\
         (allow file-read*)\n\
         (allow file-ioctl)\n",
    );
    match sb.fs {
        SandboxFs::Off => p.push_str("(allow file-write*)\n"),
        SandboxFs::WorkspaceWrite | SandboxFs::ReadOnly => {
            p.push_str(
                "(allow file-write* (literal \"/dev/null\") (literal \"/dev/zero\") \
                 (literal \"/dev/dtracehelper\") (literal \"/dev/tty\"))\n",
            );
            for dir in writable_roots(cwd, sb)? {
                p.push_str(&format!("(allow file-write* (subpath {}))\n", sbpl_quote(&dir)?));
            }
        }
    }
    for path in protected {
        p.push_str(&format!("(deny file-write* (literal {}))\n", sbpl_quote(path)?));
    }
    if sb.net == SandboxNet::Allow {
        p.push_str("(allow network*)\n(allow system-socket)\n");
    }
    Ok(p)
}

#[cfg(target_os = "macos")]
fn build_os_command(program: &str, args: &[String], cwd: &Path, sb: &SandboxCfg) -> io::Result<Command> {
    if sb.fs == SandboxFs::Off && sb.net == SandboxNet::Allow {
        let mut cmd = Command::new(program);
        cmd.args(args);
        return Ok(cmd);
    }
    let profile = seatbelt_profile(cwd, sb)?;
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    cmd.arg("-p").arg(profile).arg("--").arg(program).args(args);
    Ok(cmd)
}

#[cfg(target_os = "linux")]
fn build_os_command(program: &str, args: &[String], cwd: &Path, sb: &SandboxCfg) -> io::Result<Command> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let mut cmd = Command::new(program);
    cmd.args(args);
    if sb.fs == SandboxFs::Off && sb.net == SandboxNet::Allow {
        return Ok(cmd);
    }
    let fs_mode = sb.fs;
    let net_mode = sb.net;
    let writable_cstrs: Vec<CString> = if fs_mode != SandboxFs::Off {
        let mut list = Vec::new();
        for p in writable_roots(cwd, sb)? {
            if p.exists() {
                list.push(CString::new(p.as_os_str().as_bytes())?);
            }
        }
        for dev in ["/dev/null", "/dev/zero", "/dev/tty"] {
            if Path::new(dev).exists() {
                list.push(CString::new(dev)?);
            }
        }
        list
    } else {
        Vec::new()
    };
    let root_cstr = CString::new("/")?;
    // SAFETY: `pre_exec` closure runs in the child between fork and exec and uses only
    // async-signal-safe syscalls with pre-allocated CStrings (zero heap allocation).
    unsafe {
        cmd.pre_exec(move || linux::apply(&root_cstr, &writable_cstrs, fs_mode, net_mode));
    }
    Ok(cmd)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn build_os_command(program: &str, args: &[String], _cwd: &Path, sb: &SandboxCfg) -> io::Result<Command> {
    if sb.fs != SandboxFs::Off || sb.net != SandboxNet::Allow {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "OS sandbox is only supported on Linux and macOS; set `sandbox: { fs: off, net: allow }` on this platform",
        ));
    }
    let mut cmd = Command::new(program);
    cmd.args(args);
    Ok(cmd)
}

#[cfg(target_os = "linux")]
pub(crate) mod linux {
    use crate::config::{SandboxFs, SandboxNet};
    use std::ffi::CString;
    use std::io;

    const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1 << 0;
    const LANDLOCK_RULE_PATH_BENEATH: libc::c_int = 1;

    const FS_EXECUTE: u64 = 1 << 0;
    const FS_WRITE_FILE: u64 = 1 << 1;
    const FS_READ_FILE: u64 = 1 << 2;
    const FS_READ_DIR: u64 = 1 << 3;
    const FS_TRUNCATE: u64 = 1 << 14;
    const FS_IOCTL_DEV: u64 = 1 << 15;

    const READ_ONLY_ACCESS: u64 = FS_EXECUTE | FS_READ_FILE | FS_READ_DIR;
    const FILE_ONLY_ACCESS: u64 = FS_EXECUTE | FS_WRITE_FILE | FS_READ_FILE | FS_TRUNCATE | FS_IOCTL_DEV;

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
    }

    #[repr(C, packed)]
    struct PathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }

    #[repr(C)]
    struct SockFilter {
        code: u16,
        jt: u8,
        jf: u8,
        k: u32,
    }

    #[repr(C)]
    struct SockFprog {
        len: u16,
        filter: *const SockFilter,
    }

    pub unsafe fn apply(
        root: &CString,
        writable: &[CString],
        fs_mode: SandboxFs,
        net_mode: SandboxNet,
    ) -> io::Result<()> {
        if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if fs_mode != SandboxFs::Off {
            unsafe { apply_landlock(root, writable)? };
        }
        if net_mode == SandboxNet::Deny {
            unsafe { apply_seccomp_net_deny()? };
        }
        Ok(())
    }

    unsafe fn apply_landlock(root: &CString, writable: &[CString]) -> io::Result<()> {
        let abi = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<RulesetAttr>(),
                0usize,
                LANDLOCK_CREATE_RULESET_VERSION,
            )
        };
        if abi < 0 {
            let err = io::Error::last_os_error();
            return Err(io::Error::new(
                err.kind(),
                format!("Landlock unavailable ({err}); set `sandbox: {{ fs: off }}` if this kernel lacks Landlock"),
            ));
        }
        let handled: u64 = match abi {
            1 => (1 << 13) - 1,
            2 => (1 << 14) - 1,
            3 | 4 => (1 << 15) - 1,
            _ => (1 << 16) - 1,
        };
        let attr = RulesetAttr { handled_access_fs: handled };
        let ruleset_fd = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &attr as *const RulesetAttr,
                std::mem::size_of::<RulesetAttr>(),
                0u32,
            )
        };
        if ruleset_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let ruleset_fd = ruleset_fd as libc::c_int;
        let res = unsafe {
            add_path_rule(ruleset_fd, root, READ_ONLY_ACCESS & handled).and_then(|()| {
                for path in writable {
                    add_path_rule(ruleset_fd, path, handled)?;
                }
                if libc::syscall(libc::SYS_landlock_restrict_self, ruleset_fd, 0u32) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            })
        };
        unsafe {
            libc::close(ruleset_fd);
        }
        res
    }

    unsafe fn add_path_rule(ruleset_fd: libc::c_int, path: &CString, access: u64) -> io::Result<()> {
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let is_dir = unsafe { libc::fstat(fd, &mut st) } == 0 && (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
        let allowed = if is_dir { access } else { access & FILE_ONLY_ACCESS };
        let rule = PathBeneathAttr { allowed_access: allowed, parent_fd: fd };
        let rc = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset_fd,
                LANDLOCK_RULE_PATH_BENEATH,
                &rule as *const PathBeneathAttr,
                0u32,
            )
        };
        let err = if rc < 0 { Some(io::Error::last_os_error()) } else { None };
        unsafe {
            libc::close(fd);
        }
        match err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    #[cfg(target_arch = "x86_64")]
    const EXPECTED_ARCH: u32 = 0xc000_003e; // AUDIT_ARCH_X86_64
    #[cfg(target_arch = "aarch64")]
    const EXPECTED_ARCH: u32 = 0xc000_00b7; // AUDIT_ARCH_AARCH64

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    unsafe fn apply_seccomp_net_deny() -> io::Result<()> {
        const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
        const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;

        let filter = [
            // [0] load seccomp_data.arch (offset 4)
            SockFilter { code: 0x20, jt: 0, jf: 0, k: 4 },
            // [1] if arch != EXPECTED_ARCH -> jump to [8] ALLOW
            SockFilter { code: 0x15, jt: 0, jf: 6, k: EXPECTED_ARCH },
            // [2] load seccomp_data.nr (offset 0)
            SockFilter { code: 0x20, jt: 0, jf: 0, k: 0 },
            // [3] if nr != SYS_socket -> jump to [8] ALLOW
            SockFilter { code: 0x15, jt: 0, jf: 4, k: libc::SYS_socket as u32 },
            // [4] load seccomp_data.args[0] low 32 bits (domain, offset 16)
            SockFilter { code: 0x20, jt: 0, jf: 0, k: 16 },
            // [5] if domain == AF_INET -> jump to [7] ERRNO
            SockFilter { code: 0x15, jt: 1, jf: 0, k: libc::AF_INET as u32 },
            // [6] if domain == AF_INET6 -> [7] ERRNO else [8] ALLOW
            SockFilter { code: 0x15, jt: 0, jf: 1, k: libc::AF_INET6 as u32 },
            // [7] deny with EACCES
            SockFilter { code: 0x06, jt: 0, jf: 0, k: SECCOMP_RET_ERRNO | (libc::EACCES as u32) },
            // [8] allow
            SockFilter { code: 0x06, jt: 0, jf: 0, k: SECCOMP_RET_ALLOW },
        ];
        let prog = SockFprog { len: filter.len() as u16, filter: filter.as_ptr() };
        let rc = unsafe { libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &prog as *const SockFprog, 0, 0) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    unsafe fn apply_seccomp_net_deny() -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "seccomp net:deny is only supported on x86_64 and aarch64"))
    }
}

#[cfg(test)]
#[path = "tests/sandbox.rs"]
mod tests;
