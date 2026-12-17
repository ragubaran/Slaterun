use super::*;
use crate::script::run_cmd;

fn sh(s: &str) -> Vec<String> {
    vec!["sh".into(), "-c".into(), s.into()]
}

#[test]
fn sbpl_quote_escapes_quotes_and_rejects_control_chars() {
    assert_eq!(sbpl_quote(Path::new("/tmp/a \"b\"\\c")).unwrap(), "\"/tmp/a \\\"b\\\"\\\\c\"");
    assert!(sbpl_quote(Path::new("/tmp/bad\nline")).is_err());

    let dir = tempfile::tempdir().unwrap();
    let off = SandboxCfg { fs: SandboxFs::Off, net: SandboxNet::Allow, ..Default::default() };
    let prof_off = seatbelt_profile(dir.path(), &off, None).unwrap();
    assert!(prof_off.contains("(allow file-write*)") && prof_off.contains("(allow network*)"));

    let ws = SandboxCfg {
        fs: SandboxFs::WorkspaceWrite,
        net: SandboxNet::Deny,
        writable: vec![PathBuf::from("nonexistent_subdir/nested")],
        ..Default::default()
    };
    let prof_ws = seatbelt_profile(dir.path(), &ws, None).unwrap();
    assert!(prof_ws.contains("nonexistent_subdir/nested") && !prof_ws.contains("(allow network*)"));

    let proxy = SandboxCfg { net: SandboxNet::Proxy, ..Default::default() };
    let prof_proxy = seatbelt_profile(dir.path(), &proxy, Some(54321)).unwrap();
    assert!(
        prof_proxy.contains("(allow network-outbound (remote ip \"localhost:54321\"))"),
        "{prof_proxy}"
    );
    assert!(!prof_proxy.contains("(allow network*)\n"), "proxy mode must not also allow unrestricted network");
}

#[cfg(target_os = "linux")]
#[test]
fn linux_apply_landlock_and_seccomp_in_subprocess() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    if std::env::var_os("SLATERUN_SANDBOX_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "sandbox::tests::linux_apply_landlock_and_seccomp_in_subprocess", "--nocapture"])
            .env("SLATERUN_SANDBOX_CHILD", "1")
            .status()
            .unwrap();
        assert!(status.success(), "sandbox child failed: {status}");
        return;
    }

    let ws = tempfile::tempdir().unwrap();
    let target_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    let _ = std::fs::create_dir_all(&target_dir);
    let root = CString::new("/").unwrap();
    let mut writable = vec![
        CString::new(ws.path().as_os_str().as_bytes()).unwrap(),
        CString::new(target_dir.as_os_str().as_bytes()).unwrap(),
    ];
    if Path::new("/dev/null").exists() {
        writable.push(CString::new("/dev/null").unwrap());
    }

    unsafe { linux::apply(&root, &writable, SandboxFs::WorkspaceWrite, SandboxNet::Deny, None) }.unwrap();
    let denied_file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).open("/etc/slaterun_denied_test");
    assert!(denied_file.is_err(), "Landlock should block writing to /etc");
    let sock = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
    assert!(sock < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EACCES));
    // io_uring can open sockets without calling socket(2), so its setup call is refused too (number 425 on both arches).
    let rc = unsafe { libc::syscall(425 as libc::c_long, 1u32, std::ptr::null_mut::<u8>()) };
    assert!(rc < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EACCES), "io_uring_setup must be refused");
}

/// `sandbox.net: proxy` on a real process: TCP `connect()` works to the one port passed in, is refused
/// (`EACCES`, from Landlock) to any other port, and `socket(AF_INET, SOCK_DGRAM)` (UDP) is refused too
/// (`EACCES`, from seccomp — Landlock's network rule does not cover UDP).
#[cfg(target_os = "linux")]
#[test]
fn linux_apply_net_proxy_restricts_connect_to_the_one_port_in_subprocess() {
    use std::net::TcpListener;

    if std::env::var_os("SLATERUN_SANDBOX_CHILD").is_none() {
        // Two loopback listeners the parent keeps bound: the child must reach only the "allowed" one. The
        // child's connect to `other` is refused at the Landlock layer, before any SYN reaches this process,
        // so `other` never needs (and must not try) to accept a connection — only `allowed` does.
        let allowed = TcpListener::bind("127.0.0.1:0").unwrap();
        let other = TcpListener::bind("127.0.0.1:0").unwrap();
        let (allowed_port, other_port) = (allowed.local_addr().unwrap().port(), other.local_addr().unwrap().port());
        let h1 = std::thread::spawn(move || allowed.accept());

        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "sandbox::tests::linux_apply_net_proxy_restricts_connect_to_the_one_port_in_subprocess", "--nocapture"])
            .env("SLATERUN_SANDBOX_CHILD", "1")
            .env("SLATERUN_TEST_ALLOWED_PORT", allowed_port.to_string())
            .env("SLATERUN_TEST_OTHER_PORT", other_port.to_string())
            .status()
            .unwrap();
        assert!(status.success(), "sandbox child failed: {status}");
        let _ = h1.join();
        drop(other);
        return;
    }

    let allowed_port: u16 = std::env::var("SLATERUN_TEST_ALLOWED_PORT").unwrap().parse().unwrap();
    let other_port: u16 = std::env::var("SLATERUN_TEST_OTHER_PORT").unwrap().parse().unwrap();

    let root = std::ffi::CString::new("/").unwrap();
    unsafe { linux::apply(&root, &[], SandboxFs::Off, SandboxNet::Proxy, Some(allowed_port)) }.unwrap();

    use std::net::TcpStream;
    TcpStream::connect(("127.0.0.1", allowed_port)).expect("connect to the allowed port must succeed");
    let err = TcpStream::connect(("127.0.0.1", other_port)).expect_err("connect to any other port must be refused");
    assert_eq!(err.raw_os_error(), Some(libc::EACCES), "{err}");

    let udp = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
    assert!(udp < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EACCES), "UDP must still be refused");
    let unix = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    assert!(unix >= 0, "a non-INET socket must still be allowed: {}", io::Error::last_os_error());
}

/// Runs the `net: deny` program over a synthetic `seccomp_data` (syscall number, arch, first argument). It uses the
/// four opcodes the program uses: load word, jump if equal, jump if bits set, return.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
fn seccomp_verdict(arch: u32, nr: u32, arg0: u32) -> u32 {
    let filter = linux::net_deny_filter();
    let data = |offset: u32| match offset {
        0 => nr,
        4 => arch,
        16 => arg0,
        o => panic!("unexpected load at offset {o}"),
    };
    let (mut acc, mut pc) = (0u32, 0usize);
    loop {
        let i = &filter[pc];
        pc += 1;
        match i.code {
            0x20 => acc = data(i.k),
            0x15 => pc += usize::from(if acc == i.k { i.jt } else { i.jf }),
            0x45 => pc += usize::from(if acc & i.k != 0 { i.jt } else { i.jf }),
            0x06 => return i.k,
            c => panic!("unexpected opcode {c:#x}"),
        }
    }
}

/// Same as `seccomp_verdict`, but over `net_proxy_filter()` and also feeding `args[1]` (offset 24, socket type)
/// and `args[2]` (offset 32, socket protocol).
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
fn proxy_seccomp_verdict(arch: u32, nr: u32, arg0: u32, arg1: u32, arg2: u32) -> u32 {
    let filter = linux::net_proxy_filter();
    let data = |offset: u32| match offset {
        0 => nr,
        4 => arch,
        16 => arg0,
        24 => arg1,
        32 => arg2,
        o => panic!("unexpected load at offset {o}"),
    };
    let (mut acc, mut pc) = (0u32, 0usize);
    loop {
        let i = &filter[pc];
        pc += 1;
        match i.code {
            0x20 => acc = data(i.k),
            0x15 => pc += usize::from(if acc == i.k { i.jt } else { i.jf }),
            0x45 => pc += usize::from(if acc & i.k != 0 { i.jt } else { i.jf }),
            0x06 => return i.k,
            c => panic!("unexpected opcode {c:#x}"),
        }
    }
}

#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[test]
fn seccomp_proxy_filter_only_allows_tcp_stream_sockets() {
    use linux::{ALLOW, DENY, EXPECTED_ARCH};
    let socket = libc::SYS_socket as u32;
    let stream = libc::SOCK_STREAM as u32;

    assert_eq!(proxy_seccomp_verdict(EXPECTED_ARCH, socket, libc::AF_INET as u32, stream, 0), ALLOW);
    assert_eq!(proxy_seccomp_verdict(EXPECTED_ARCH, socket, libc::AF_INET as u32, stream, libc::IPPROTO_TCP as u32), ALLOW);
    assert_eq!(
        proxy_seccomp_verdict(EXPECTED_ARCH, socket, libc::AF_INET6 as u32, stream | libc::SOCK_CLOEXEC as u32, 0),
        ALLOW
    );
    // A stream protocol other than TCP (e.g. SCTP) matches the domain/type checks but must still be denied:
    // Landlock's `NET_CONNECT_TCP` right does not cover it, so allowing the socket would be an unrestricted bypass.
    assert_eq!(
        proxy_seccomp_verdict(EXPECTED_ARCH, socket, libc::AF_INET as u32, stream, libc::IPPROTO_SCTP as u32),
        DENY,
        "a non-TCP stream protocol must be denied"
    );
    assert_eq!(proxy_seccomp_verdict(EXPECTED_ARCH, socket, libc::AF_INET as u32, libc::SOCK_DGRAM as u32, 0), DENY, "UDP");
    assert_eq!(proxy_seccomp_verdict(EXPECTED_ARCH, socket, libc::AF_UNIX as u32, stream, 0), ALLOW, "non-INET is untouched");
}

#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[test]
fn seccomp_net_filter_refuses_sockets_io_uring_and_other_abis() {
    use linux::{ALLOW, DENY, EXPECTED_ARCH};
    let socket = libc::SYS_socket as u32;
    let read = libc::SYS_read as u32;
    assert_eq!(seccomp_verdict(EXPECTED_ARCH, socket, libc::AF_INET as u32), DENY);
    assert_eq!(seccomp_verdict(EXPECTED_ARCH, socket, libc::AF_INET6 as u32), DENY);
    assert_eq!(seccomp_verdict(EXPECTED_ARCH, socket, libc::AF_UNIX as u32), ALLOW);
    assert_eq!(seccomp_verdict(EXPECTED_ARCH, read, libc::AF_INET as u32), ALLOW, "only socket looks at args[0]");
    assert_eq!(seccomp_verdict(EXPECTED_ARCH, 425, 0), DENY, "io_uring_setup");
    // Another ABI has its own syscall numbers, so none of the checks above would match: refuse it whole.
    for arch in [0x4000_0003u32 /* i386 */, 0x4000_0028 /* arm */] {
        assert_eq!(seccomp_verdict(arch, read, 0), DENY, "{arch:#x}");
        assert_eq!(seccomp_verdict(arch, 102, 1), DENY, "{arch:#x} socketcall");
    }
    #[cfg(target_arch = "x86_64")]
    assert_eq!(seccomp_verdict(EXPECTED_ARCH, 0x4000_0000 | socket, libc::AF_INET as u32), DENY, "x32 socket");
}

#[tokio::test]
async fn env_scrubbing_strips_unlisted_vars_and_forwards_allowlist() {
    // `CARGO_MANIFEST_DIR` is always set by `cargo test` and is not in `SAFE_ENV`.
    let expected = env!("CARGO_MANIFEST_DIR");
    let dir = tempfile::tempdir().unwrap();

    let default_sb = SandboxCfg::default();
    let (out, err, _) = run_cmd(&sh("printf '%s' \"${CARGO_MANIFEST_DIR:-}\""), dir.path(), None, 5, &default_sb).await;
    assert!(!err, "{out}");
    assert_eq!(out, "", "unlisted env var leaked into sandboxed child");

    let allowed_sb = SandboxCfg { env: vec!["CARGO_MANIFEST_DIR".into()], ..Default::default() };
    let (out, err, _) = run_cmd(&sh("printf '%s' \"${CARGO_MANIFEST_DIR:-}\""), dir.path(), None, 5, &allowed_sb).await;
    assert!(!err, "{out}");
    assert_eq!(out, expected);
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn workspace_write_and_read_only_enforce_filesystem_boundaries() {
    // Place test dirs under `target/` rather than `$TMPDIR`, since `$TMPDIR` is writable in `workspace-write`.
    let target_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    std::fs::create_dir_all(&target_dir).unwrap();
    let ws = tempfile::tempdir_in(&target_dir).unwrap();
    let outside = tempfile::tempdir_in(&target_dir).unwrap();

    let sb = SandboxCfg::default(); // fs: workspace-write, net: deny
    // Writing inside workspace succeeds.
    let (out, err, _) = run_cmd(&sh("echo ok > inside.txt"), ws.path(), None, 5, &sb).await;
    assert!(!err, "{out}");
    assert_eq!(std::fs::read_to_string(ws.path().join("inside.txt")).unwrap().trim(), "ok");

    // Writing outside workspace (and outside /tmp) is blocked by the OS sandbox.
    let victim = outside.path().join("pwned.txt");
    let cmd = format!("echo bad > '{}'", victim.display());
    let (_out, err, _) = run_cmd(&sh(&cmd), ws.path(), None, 5, &sb).await;
    assert!(err, "write outside workspace should have failed");
    assert!(!victim.exists(), "sandbox allowed creating {}", victim.display());

    // Adding `outside` to `sandbox.writable` allows writing there.
    let extra_sb = SandboxCfg { writable: vec![outside.path().to_path_buf()], ..Default::default() };
    let (out, err, _) = run_cmd(&sh(&cmd), ws.path(), None, 5, &extra_sb).await;
    assert!(!err, "{out}");
    assert!(victim.exists());

    // `fs: read-only` blocks writing even inside the workspace itself.
    let ro_sb = SandboxCfg { fs: SandboxFs::ReadOnly, ..Default::default() };
    let (_out, err, _) = run_cmd(&sh("echo nope > ro.txt"), ws.path(), None, 5, &ro_sb).await;
    assert!(err, "write in read-only sandbox should have failed");
    assert!(!ws.path().join("ro.txt").exists());
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn network_deny_blocks_inet_sockets() {
    let dir = tempfile::tempdir().unwrap();
    // Python checks specifically for PermissionError (EPERM on macOS Seatbelt, EACCES on Linux seccomp).
    let py = vec![
        "python3".into(),
        "-c".into(),
        r#"
import errno, socket, sys
try:
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.settimeout(0.5)
    s.connect(('127.0.0.1', 9))
except PermissionError:
    print('blocked-by-sandbox')
    sys.exit(0)
except OSError as e:
    if e.errno in (errno.EPERM, errno.EACCES):
        print('blocked-by-sandbox')
        sys.exit(0)
    print(f'unexpected-oserror:{e}')
    sys.exit(2)
print('connected')
sys.exit(3)
"#
        .into(),
    ];
    let (out, err, _) = run_cmd(&py, dir.path(), None, 5, &SandboxCfg::default()).await;
    assert!(!err && out.trim() == "blocked-by-sandbox", "net:deny did not block socket: {out}");
}

#[test]
fn seatbelt_denies_writes_to_the_run_log_after_the_allow_rules() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("slaterun.db");
    let profile = seatbelt_profile_for(dir.path(), &SandboxCfg::default(), std::slice::from_ref(&log), None).unwrap();
    let allow = profile.find("(allow file-write* (subpath").expect("workspace allow rule");
    let deny = profile.find(&format!("(deny file-write* (literal {}))", sbpl_quote(&log).unwrap())).expect("run log deny rule");
    assert!(deny > allow, "later rules win in Seatbelt, so the deny must come last:\n{profile}");
}

#[test]
fn seatbelt_refuses_to_rename_the_directories_that_hold_the_run_log() {
    let dir = tempfile::tempdir().unwrap();
    let log = PathBuf::from("/work/runs/slaterun.db");
    let profile = seatbelt_profile_for(dir.path(), &SandboxCfg::default(), &[log], None).unwrap();
    for d in ["/work/runs", "/work"] {
        assert!(profile.contains(&format!("(deny file-write-unlink (literal \"{d}\"))")), "{d}:\n{profile}");
    }
    assert!(!profile.contains("(literal \"/\")"), "the root cannot be renamed and must not be listed");
}

#[cfg(target_os = "macos")]
#[test]
fn seatbelt_blocks_moving_the_directory_that_holds_the_run_log() {
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("runs")).unwrap();
    let log = root.join("runs/slaterun.db");
    std::fs::write(&log, "log").unwrap();
    let profile = seatbelt_profile_for(&root, &SandboxCfg::default(), std::slice::from_ref(&log), None).unwrap();
    // Moving the directory would put the log at a path the literal deny rule does not match.
    let script = "mv runs moved; echo forged >> moved/slaterun.db; echo forged >> runs/slaterun.db";
    std::process::Command::new("/usr/bin/sandbox-exec")
        .arg("-p")
        .arg(&profile)
        .args(["--", "sh", "-c", script])
        .current_dir(&root)
        .output()
        .unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "log");
    assert!(!root.join("moved").exists());
}

/// A hard link is a second name for the same inode, so linking an outside file into the workspace would let
/// `write_file` (which runs outside the sandbox) modify it. The sandbox must refuse to create such a link.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn sandboxed_commands_cannot_hard_link_outside_files_into_the_workspace() {
    if !Path::new("/etc/hosts").exists() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let script = "ln /etc/hosts alias.txt 2>/dev/null; if [ -e alias.txt ]; then echo linked; else echo refused; fi";
    let (out, _, _) = run_cmd(&sh(script), dir.path(), None, 5, &SandboxCfg::default()).await;
    assert_eq!(out.trim(), "refused", "an outside file was hard-linked into the workspace");
}

#[test]
fn a_log_is_exposed_when_the_sandbox_can_write_its_directory() {
    let dir = tempfile::tempdir().unwrap();
    // The log path is canonical in real use (`protect_run_log` canonicalizes it); on macOS the temp dir is a symlink.
    let root = dir.path().canonicalize().unwrap();
    let sb = SandboxCfg::default();
    assert!(log_exposed_at(&root.join("slaterun.db"), &root, &sb), "inside the project");
    assert!(!log_exposed_at(Path::new("/slaterun-state-not-writable/x.db"), &root, &sb), "outside every writable root");
    let off = SandboxCfg { fs: SandboxFs::Off, ..SandboxCfg::default() };
    assert!(log_exposed_at(Path::new("/slaterun-state-not-writable/x.db"), &root, &off), "fs: off can write anywhere");
    let read_only = SandboxCfg { fs: SandboxFs::ReadOnly, ..SandboxCfg::default() };
    assert!(!log_exposed_at(&root.join("slaterun.db"), &root, &read_only), "read-only cannot write at all");
}

#[test]
fn protected_paths_are_absolute_and_resolve_symlinks_even_before_the_directory_exists() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("real")).unwrap();
    symlink(root.join("real"), root.join("link")).unwrap();

    // A relative --db and --state-dir, the state directory not created yet and reached through a symlink.
    let paths = protected_paths(Path::new("t.db"), Some(Path::new("link/state")), &root);
    assert_eq!(paths[0], root.join("t.db"));
    assert_eq!(paths[1], root.join("t.db-wal"));
    assert_eq!(paths[2], root.join("t.db-shm"));
    assert_eq!(paths[3], root.join("real/state/anchors"), "{paths:?}");
    assert!(paths.iter().all(|p| p.is_absolute()));
    assert_eq!(protected_paths(Path::new("t.db"), None, &root).len(), 3);
}
