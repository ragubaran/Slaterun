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
use crate::netproxy::{NetPolicy, NetProxy};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tokio::process::Command;

/// The run log (`--db` plus its `-wal` and `-shm` files), which agents must not be able to rewrite.
static RUN_LOG: OnceLock<Vec<PathBuf>> = OnceLock::new();

/// Registers the run log, and the anchor file in `state` if there is one, as off-limits to sandboxed commands
/// (Seatbelt deny rule) and to `write_file`.
pub fn protect_run_log(db: &Path, state: Option<&Path>) {
    let paths = protected_paths(db, state, &std::env::current_dir().unwrap_or_default());
    if !paths.is_empty() {
        let _ = RUN_LOG.set(paths);
    }
}

/// The files agents must not write, as the OS will see them: absolute, with symlinks in the existing part of the path
/// resolved (a directory that does not exist yet keeps its name). A Seatbelt rule only matches the real path.
fn protected_paths(db: &Path, state: Option<&Path>, cwd: &Path) -> Vec<PathBuf> {
    let absolute = |p: &Path| if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) };
    let resolve = |p: PathBuf| canonicalize_existing_prefix(&p).unwrap_or(p);
    let abs = absolute(db);
    let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else { return Vec::new() };
    let base = resolve(parent.to_path_buf()).join(name);
    let mut paths = vec![base.clone()];
    for suffix in ["-wal", "-shm"] {
        let mut p = base.clone().into_os_string();
        p.push(suffix);
        paths.push(p.into());
    }
    if let Some(state) = state {
        paths.push(crate::state::anchors_path(&resolve(absolute(state))));
    }
    paths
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

/// Whether an open file is the run log, by device and inode. `is_run_log` checks a path, which can change between the
/// check and the open; this checks the file that was actually opened.
pub fn is_run_log_file(f: &std::fs::File) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Some(log), Ok(m)) = (RUN_LOG.get(), f.metadata()) else { return false };
    log.iter().any(|p| std::fs::metadata(p).is_ok_and(|l| (l.dev(), l.ino()) == (m.dev(), m.ino())))
}

/// True when the run log sits inside a directory that `sb` lets sandboxed commands write. On Linux, Landlock
/// cannot carve a file out of a writable directory, so a `shell` tool could rewrite the log there.
pub fn run_log_exposed(cwd: &Path, sb: &SandboxCfg) -> bool {
    RUN_LOG.get().is_some_and(|paths| paths.iter().any(|p| log_exposed_at(p, cwd, sb)))
}

/// Whether a log at `log` is somewhere a sandboxed command can write: anywhere with `fs: off`, otherwise under one
/// of the writable roots.
pub fn log_exposed_at(log: &Path, cwd: &Path, sb: &SandboxCfg) -> bool {
    sb.fs == SandboxFs::Off || writable_roots(cwd, sb).is_ok_and(|roots| roots.iter().any(|r| log.starts_with(r)))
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

fn net_policy(sb: &SandboxCfg) -> NetPolicy {
    NetPolicy { allow: sb.net_allow.clone(), deny_private: sb.net_deny_private }
}

/// Builds a `tokio::process::Command` configured with environment scrubbing and the active OS sandbox. When
/// `sb.net` is `proxy`, also starts the loopback proxy the child's `HTTP_PROXY`/`HTTPS_PROXY` point at; the
/// returned `NetProxy` must stay alive (and be asked for `drain_events` to log them) until the child exits,
/// since dropping it tears the proxy down.
pub async fn command(program: &str, args: &[String], cwd: &Path, sb: &SandboxCfg) -> io::Result<(Command, Option<NetProxy>)> {
    let proxy = match sb.net {
        SandboxNet::Proxy => Some(NetProxy::start(net_policy(sb)).await?),
        _ => None,
    };
    let port = proxy.as_ref().map(|p| p.port);
    let mut cmd = build_os_command(program, args, cwd, sb, port)?;
    cmd.current_dir(cwd);
    apply_env(&mut cmd, sb, port);
    Ok((cmd, proxy))
}

fn apply_env(cmd: &mut Command, sb: &SandboxCfg, proxy_port: Option<u16>) {
    cmd.env_clear();
    for (k, v) in std::env::vars_os() {
        let Some(name) = k.to_str() else { continue };
        let baseline = SAFE_ENV.contains(&name) || name.starts_with("LC_");
        let allowed = sb.env.iter().any(|e| e == name);
        if baseline || allowed {
            cmd.env(k, v);
        }
    }
    if let Some(port) = proxy_port {
        let proxy = format!("http://127.0.0.1:{port}");
        for var in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"] {
            cmd.env(var, &proxy);
        }
        cmd.env("NO_PROXY", "").env("no_proxy", "");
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
pub fn seatbelt_profile(cwd: &Path, sb: &SandboxCfg, proxy_port: Option<u16>) -> io::Result<String> {
    seatbelt_profile_for(cwd, sb, RUN_LOG.get().map(Vec::as_slice).unwrap_or_default(), proxy_port)
}

/// Like `seatbelt_profile`, with `protected` paths denied for writing after every allow rule (later rules win).
pub fn seatbelt_profile_for(cwd: &Path, sb: &SandboxCfg, protected: &[PathBuf], proxy_port: Option<u16>) -> io::Result<String> {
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
    // The rule above matches the log's path. Renaming a directory that contains the log would put it at a path the
    // rule no longer matches, so refuse to rename or remove every ancestor directory as well.
    let ancestors: BTreeSet<&Path> =
        protected.iter().flat_map(|log| log.ancestors().skip(1)).filter(|dir| dir.parent().is_some()).collect();
    for dir in ancestors {
        p.push_str(&format!("(deny file-write-unlink (literal {}))\n", sbpl_quote(dir)?));
    }
    match (sb.net, proxy_port) {
        (SandboxNet::Allow, _) => p.push_str("(allow network*)\n(allow system-socket)\n"),
        // Only this one loopback port is reachable: Seatbelt checks the remote address itself, so this
        // holds even though the port the proxy picked is otherwise just an ordinary ephemeral port.
        (SandboxNet::Proxy, Some(port)) => {
            p.push_str(&format!("(allow network-outbound (remote ip \"localhost:{port}\"))\n(allow system-socket)\n"))
        }
        (SandboxNet::Proxy, None) | (SandboxNet::Deny, _) => {}
    }
    Ok(p)
}

#[cfg(target_os = "macos")]
fn build_os_command(program: &str, args: &[String], cwd: &Path, sb: &SandboxCfg, proxy_port: Option<u16>) -> io::Result<Command> {
    if sb.fs == SandboxFs::Off && sb.net == SandboxNet::Allow {
        let mut cmd = Command::new(program);
        cmd.args(args);
        return Ok(cmd);
    }
    let profile = seatbelt_profile(cwd, sb, proxy_port)?;
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    cmd.arg("-p").arg(profile).arg("--").arg(program).args(args);
    Ok(cmd)
}

#[cfg(target_os = "linux")]
fn build_os_command(program: &str, args: &[String], cwd: &Path, sb: &SandboxCfg, proxy_port: Option<u16>) -> io::Result<Command> {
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
        cmd.pre_exec(move || linux::apply(&root_cstr, &writable_cstrs, fs_mode, net_mode, proxy_port));
    }
    Ok(cmd)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn build_os_command(program: &str, args: &[String], _cwd: &Path, sb: &SandboxCfg, _proxy_port: Option<u16>) -> io::Result<Command> {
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
    pub struct SockFilter {
        pub code: u16,
        pub jt: u8,
        pub jf: u8,
        pub k: u32,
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
        proxy_port: Option<u16>,
    ) -> io::Result<()> {
        if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if fs_mode != SandboxFs::Off {
            unsafe { apply_landlock(root, writable)? };
        }
        match net_mode {
            SandboxNet::Deny => unsafe { apply_seccomp_net_deny()? },
            SandboxNet::Proxy => {
                let port = proxy_port
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "sandbox.net: proxy with no running proxy"))?;
                unsafe { apply_landlock_net_proxy(port)? };
                unsafe { apply_seccomp_net_proxy()? };
            }
            SandboxNet::Allow => {}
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

    const LANDLOCK_ACCESS_NET_CONNECT_TCP: u64 = 1 << 1;
    const LANDLOCK_RULE_NET_PORT: libc::c_int = 2;

    /// ABI v4 adds a second field (zero on an older kernel's `landlock_ruleset_attr`, which only has
    /// `handled_access_fs`); the probe call still needs the right size for the kernel to fill in the ABI it
    /// actually supports when we pass a null attribute pointer.
    #[repr(C)]
    struct NetRulesetAttr {
        handled_access_fs: u64,
        handled_access_net: u64,
    }

    #[repr(C, packed)]
    struct NetPortAttr {
        allowed_access: u64,
        port: u64,
    }

    /// Restricts outbound TCP `connect()` to port `port` only, via Landlock ABI v4
    /// (`LANDLOCK_ACCESS_NET_CONNECT_TCP`, kernel >= 6.7). Fails closed with a clear error on an older kernel,
    /// rather than silently running `sandbox.net: proxy` with no kernel enforcement at all.
    ///
    /// **Known limit:** Landlock's network rule keys on the port number alone, not the destination address, so
    /// this does not by itself prove the child can reach only the loopback proxy — a server the child's own
    /// traffic could otherwise reach that happens to listen on the same (ephemeral, newly chosen per run)
    /// port would also be reachable, bypassing the proxy's allow-list and `deny_private` check entirely. It
    /// does cut every other port (and so almost every other destination) and is the only kernel-level net
    /// control Landlock offers; closing the gap needs a network namespace or equivalent, which an unprivileged
    /// sandbox cannot set up. Tracked as NET-2 in `docs/pending_issue.md`.
    unsafe fn apply_landlock_net_proxy(port: u16) -> io::Result<()> {
        let abi = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<NetRulesetAttr>(),
                0usize,
                LANDLOCK_CREATE_RULESET_VERSION,
            )
        };
        if abi < 4 {
            let detail =
                if abi < 0 { io::Error::last_os_error().to_string() } else { format!("kernel only supports ABI {abi}") };
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "sandbox.net: proxy needs Landlock ABI v4 (kernel >= 6.7) to restrict outbound connections to the \
                     proxy port ({detail}); refusing to start rather than run the proxy with no kernel enforcement. \
                     Use `net: deny` or `net: allow` on this kernel instead."
                ),
            ));
        }
        let attr = NetRulesetAttr { handled_access_fs: 0, handled_access_net: LANDLOCK_ACCESS_NET_CONNECT_TCP };
        let ruleset_fd = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &attr as *const NetRulesetAttr,
                std::mem::size_of::<NetRulesetAttr>(),
                0u32,
            )
        };
        if ruleset_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let ruleset_fd = ruleset_fd as libc::c_int;
        let rule = NetPortAttr { allowed_access: LANDLOCK_ACCESS_NET_CONNECT_TCP, port: port as u64 };
        let res: io::Result<()> = unsafe {
            (|| {
                if libc::syscall(libc::SYS_landlock_add_rule, ruleset_fd, LANDLOCK_RULE_NET_PORT, &rule as *const NetPortAttr, 0u32)
                    < 0
                {
                    return Err(io::Error::last_os_error());
                }
                if libc::syscall(libc::SYS_landlock_restrict_self, ruleset_fd, 0u32) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            })()
        };
        unsafe {
            libc::close(ruleset_fd);
        }
        res
    }

    #[cfg(target_arch = "x86_64")]
    pub const EXPECTED_ARCH: u32 = 0xc000_003e; // AUDIT_ARCH_X86_64
    #[cfg(target_arch = "aarch64")]
    pub const EXPECTED_ARCH: u32 = 0xc000_00b7; // AUDIT_ARCH_AARCH64

    /// seccomp return values: `SECCOMP_RET_ERRNO | EACCES` and `SECCOMP_RET_ALLOW`.
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    pub const DENY: u32 = 0x0005_0000 | libc::EACCES as u32;
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    pub const ALLOW: u32 = 0x7fff_0000;
    /// `io_uring_setup` has the same number on x86_64 and aarch64.
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    const SYS_IO_URING_SETUP: u32 = 425;

    /// Where a filter jump goes: the next instruction, `n` instructions ahead, the final deny, or the final allow.
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    #[derive(Clone, Copy)]
    enum To {
        Next,
        Skip(u8),
        Deny,
        Allow,
    }

    /// The `net: deny` program as (opcode, operand, jump if true, jump if false). Opcodes: 0x20 load a word of
    /// `seccomp_data`, 0x15 jump if equal, 0x45 jump if any bit is set.
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    const STEPS: &[(u16, u32, To, To)] = &[
        (0x20, 4, To::Next, To::Next),                       // load arch
        (0x15, EXPECTED_ARCH, To::Next, To::Deny),           // another ABI (32-bit compat): refuse
        (0x20, 0, To::Next, To::Next),                       // load syscall number
        #[cfg(target_arch = "x86_64")]
        (0x45, 0x4000_0000, To::Deny, To::Next),             // x32 ABI flag: refuse
        (0x15, SYS_IO_URING_SETUP, To::Deny, To::Next),      // io_uring can open sockets itself: refuse
        (0x15, libc::SYS_socket as u32, To::Next, To::Allow),
        (0x20, 16, To::Next, To::Next),                      // load socket domain (args[0], low word)
        (0x15, libc::AF_INET as u32, To::Deny, To::Next),
        (0x15, libc::AF_INET6 as u32, To::Deny, To::Allow),
    ];

    /// The `net: deny` seccomp-bpf program. It refuses, with `EACCES`, `socket(AF_INET | AF_INET6)`, `io_uring_setup`
    /// and every syscall made through another ABI: 32-bit compat on x86_64 and the x32 ABI have their own syscall
    /// numbers, so letting them through would skip the checks. Everything else is allowed. It is built on the stack
    /// because it runs between `fork` and `exec`, where heap allocation is not safe.
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    pub fn net_deny_filter() -> [SockFilter; STEPS.len() + 2] {
        let n = STEPS.len();
        std::array::from_fn(|i| {
            if i == n {
                return SockFilter { code: 0x06, jt: 0, jf: 0, k: DENY };
            }
            if i == n + 1 {
                return SockFilter { code: 0x06, jt: 0, jf: 0, k: ALLOW };
            }
            let (code, k, yes, no) = STEPS[i];
            let jump = |to: To| match to {
                To::Next => 0,
                To::Skip(n) => n as usize,
                To::Deny => n - i - 1,
                To::Allow => n - i,
            } as u8;
            SockFilter { code, jt: jump(yes), jf: jump(no), k }
        })
    }

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    unsafe fn apply_seccomp_net_deny() -> io::Result<()> {
        let filter = net_deny_filter();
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

    /// `net: proxy`'s program: like `STEPS`, but it allows `socket(AF_INET | AF_INET6, SOCK_STREAM[|CLOEXEC][|NONBLOCK],
    /// 0 | IPPROTO_TCP)` instead of refusing every `AF_INET`/`AF_INET6` socket outright. Landlock restricts where that
    /// socket may `connect()` to (the proxy's port, see `apply_landlock_net_proxy`), but its `NET_CONNECT_TCP` right
    /// only governs real TCP sockets: without the protocol check below, `socket(AF_INET, SOCK_STREAM, IPPROTO_SCTP)`
    /// (or any other stream protocol the kernel supports) would match the domain/type checks, get allowed here, and
    /// then `connect()` anywhere, since Landlock's rule never applies to it. So every type match falls through to a
    /// shared check of the protocol argument (args[2]) instead of jumping straight to allow.
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    const PROXY_STEPS: &[(u16, u32, To, To)] = &[
        (0x20, 4, To::Next, To::Next),                  // load arch
        (0x15, EXPECTED_ARCH, To::Next, To::Deny),      // another ABI (32-bit compat): refuse
        (0x20, 0, To::Next, To::Next),                  // load syscall number
        #[cfg(target_arch = "x86_64")]
        (0x45, 0x4000_0000, To::Deny, To::Next),        // x32 ABI flag: refuse
        (0x15, SYS_IO_URING_SETUP, To::Deny, To::Next), // io_uring can open sockets itself: refuse
        (0x15, libc::SYS_socket as u32, To::Next, To::Allow),
        (0x20, 16, To::Next, To::Next),                 // load socket domain (args[0], low word)
        (0x15, libc::AF_INET as u32, To::Skip(1), To::Next), // matched: skip the AF_INET6 check below
        (0x15, libc::AF_INET6 as u32, To::Next, To::Allow), // neither: not an INET socket, nothing to restrict
        (0x20, 24, To::Next, To::Next),                 // load socket type (args[1], low word)
        (0x15, libc::SOCK_STREAM as u32, To::Skip(3), To::Next), // match: jump to the protocol check below
        (0x15, (libc::SOCK_STREAM | libc::SOCK_CLOEXEC) as u32, To::Skip(2), To::Next),
        (0x15, (libc::SOCK_STREAM | libc::SOCK_NONBLOCK) as u32, To::Skip(1), To::Next),
        (0x15, (libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK) as u32, To::Next, To::Deny),
        (0x20, 32, To::Next, To::Next),                 // load socket protocol (args[2], low word)
        (0x15, 0, To::Allow, To::Next),                 // 0: kernel picks the family's default (TCP for SOCK_STREAM)
        (0x15, libc::IPPROTO_TCP as u32, To::Allow, To::Deny),
    ];

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    pub fn net_proxy_filter() -> [SockFilter; PROXY_STEPS.len() + 2] {
        let n = PROXY_STEPS.len();
        std::array::from_fn(|i| {
            if i == n {
                return SockFilter { code: 0x06, jt: 0, jf: 0, k: DENY };
            }
            if i == n + 1 {
                return SockFilter { code: 0x06, jt: 0, jf: 0, k: ALLOW };
            }
            let (code, k, yes, no) = PROXY_STEPS[i];
            let jump = |to: To| match to {
                To::Next => 0,
                To::Skip(n) => n as usize,
                To::Deny => n - i - 1,
                To::Allow => n - i,
            } as u8;
            SockFilter { code, jt: jump(yes), jf: jump(no), k }
        })
    }

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    unsafe fn apply_seccomp_net_proxy() -> io::Result<()> {
        let filter = net_proxy_filter();
        let prog = SockFprog { len: filter.len() as u16, filter: filter.as_ptr() };
        let rc = unsafe { libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &prog as *const SockFprog, 0, 0) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    unsafe fn apply_seccomp_net_proxy() -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "seccomp net:proxy is only supported on x86_64 and aarch64"))
    }
}

#[cfg(test)]
#[path = "tests/sandbox.rs"]
mod tests;
