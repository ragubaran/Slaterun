//! Loopback HTTP/HTTPS forward proxy for `sandbox.net: proxy` (NET-1).
//!
//! Runs inside the `slaterun` process: no new service, no new dependency. A sandboxed child reaches only
//! `127.0.0.1` at an ephemeral port (the OS sandbox enforces that — see `sandbox.rs`), and the proxy is the
//! only thing that ever makes the real outbound connection, after checking the requested host against
//! `sandbox.net_allow` and the address it actually resolved to against `net_deny_private`.
//!
//! Handles `CONNECT host:port` (used for HTTPS and anything else tunneled through `HTTPS_PROXY`) and absolute-form
//! `GET http://host/path HTTP/1.1` requests (plain `HTTP_PROXY`). It never terminates TLS and holds no CA key: once
//! a `CONNECT` is approved it just copies bytes in both directions.

use crate::config::NetAllow;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::{JoinHandle, JoinSet};

/// A request line longer than this (no `\n` found yet) closes the connection instead of growing memory
/// without bound; a real HTTP proxy request line is a few hundred bytes at most.
const MAX_REQUEST_LINE: usize = 8192;
/// How long a client gets to finish sending its request line before the connection is dropped.
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// One connect attempt, recorded as a `net.request` event. The caller drains `NetProxy::events` and appends
/// each to the log itself, rather than this module writing to the log from a spawned task: `Log` is written
/// from one place in the normal flow, never from a background connection handler.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct NetEvent {
    pub host: String,
    pub port: u16,
    pub allowed: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct NetPolicy {
    pub allow: Vec<NetAllow>,
    pub deny_private: bool,
}

impl NetPolicy {
    fn matching_rule(&self, host: &str) -> Option<&NetAllow> {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.allow.iter().find(|r| {
            let pattern = r.host().to_ascii_lowercase();
            match pattern.strip_prefix("*.") {
                // A wildcard matches a subdomain, not the bare domain: `*.wikipedia.org` matches
                // `en.wikipedia.org` but not `wikipedia.org` itself (list that separately if wanted).
                Some(suffix) => {
                    host.len() > suffix.len() && host.ends_with(suffix) && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
                }
                None => host == pattern,
            }
        })
    }

    fn allows(&self, host: &str, port: u16) -> Result<(), String> {
        match self.matching_rule(host) {
            None => Err(format!("{host} is not in sandbox.net_allow")),
            Some(rule) if !rule.ports().is_empty() && !rule.ports().contains(&port) => {
                Err(format!("{host}:{port} is allowed only on port(s) {:?}", rule.ports()))
            }
            Some(_) => Ok(()),
        }
    }
}

/// True for addresses a sandboxed child must never reach, even through an allowed host name: loopback,
/// link-local, the private ranges (RFC 1918), CGNAT (RFC 6598), the cloud metadata address, and their IPv6
/// equivalents (including addresses that carry an IPv4 address embedded in them: mapped, compatible, 6to4
/// and NAT64). Checked against the address actually dialed, so DNS rebinding cannot bypass it.
pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped().or_else(|| embedded_v4(v6)) {
                return is_private_v4(v4);
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || is_special_purpose_v6(v6)
                || (v6.segments()[0] & 0xfe00) == 0xfc00 // fc00::/7, unique local
                || (v6.segments()[0] & 0xffc0) == 0xfe80 // fe80::/10, link-local
                || (v6.segments()[0] & 0xffc0) == 0xfec0 // fec0::/10, deprecated site-local
        }
    }
}

fn is_private_v4(v4: Ipv4Addr) -> bool {
    v4.is_loopback()
        || v4.is_link_local()
        || v4.is_private()
        || v4.is_broadcast()
        || v4.is_unspecified()
        || v4.is_multicast()
        || v4.octets()[0] == 0 // 0.0.0.0/8, "this network"
        || v4.octets()[0] >= 240 // 240.0.0.0/4, reserved
        || v4 == Ipv4Addr::new(169, 254, 169, 254)
        || (v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1])) // 100.64.0.0/10, CGNAT
        || (v4.octets()[0] == 198 && (18..=19).contains(&v4.octets()[1])) // 198.18.0.0/15, benchmarking
}

/// True for the whole NAT64 (`64:ff9b::/32`, both the well-known `/96` and the RFC 8215 local-use prefixes,
/// which embed an IPv4 address at varying bit offsets we do not try to extract) and Teredo (`2001::/32`)
/// ranges: both exist to carry an IPv4 address or tunnel traffic for a locally-reachable host, so the safe
/// default is to refuse the whole range rather than parse out and re-check just the one embedding we handle.
fn is_special_purpose_v6(v6: Ipv6Addr) -> bool {
    let s = v6.segments();
    (s[0] == 0x0064 && s[1] == 0xff9b) || (s[0] == 0x2001 && s[1] == 0)
}

/// An IPv4 address embedded in a non-mapped IPv6 address: the deprecated IPv4-compatible form (`::a.b.c.d`,
/// top 96 bits zero) and 6to4 (`2002::/16`, embedded in bits 16-48). Both always carry the IPv4 address at a
/// fixed bit offset, so it is checked instead of blanket-denying the whole prefix.
fn embedded_v4(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    let s = v6.segments();
    let v4_from = |hi: u16, lo: u16| Ipv4Addr::from(((hi as u32) << 16) | lo as u32);
    if s[0..6] == [0, 0, 0, 0, 0, 0] {
        Some(v4_from(s[6], s[7]))
    } else if s[0] == 0x2002 {
        Some(v4_from(s[1], s[2]))
    } else {
        None
    }
}

pub struct NetProxy {
    pub port: u16,
    events: UnboundedReceiver<NetEvent>,
    handle: JoinHandle<()>,
    /// Every spawned per-connection task, so dropping the proxy stops in-flight connections too, not just
    /// the accept loop: a hung or still-copying connection would otherwise run forever after `Drop`.
    conns: Arc<Mutex<JoinSet<()>>>,
}

impl Drop for NetProxy {
    fn drop(&mut self) {
        self.handle.abort();
        self.conns.lock().unwrap().abort_all();
    }
}

impl NetProxy {
    /// Starts the proxy on an ephemeral loopback port and returns it.
    pub async fn start(policy: NetPolicy) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let policy = Arc::new(policy);
        let (tx, events) = mpsc::unbounded_channel();
        let conns: Arc<Mutex<JoinSet<()>>> = Arc::new(Mutex::new(JoinSet::new()));
        let conns_for_loop = conns.clone();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { break };
                let policy = policy.clone();
                let tx = tx.clone();
                let mut conns = conns_for_loop.lock().unwrap();
                // Reap finished connections before adding one, so a long-running proxy does not pile up
                // completed-but-unjoined entries in the set.
                while conns.try_join_next().is_some() {}
                conns.spawn(async move {
                    let _ = handle_conn(stream, &policy, &tx).await;
                });
            }
        });
        Ok(Self { port, events, handle, conns })
    }

    /// Every `net.request` event recorded since the last call. Call after the sandboxed command finishes so no
    /// write races the one that logs the command's own result.
    pub fn drain_events(&mut self) -> Vec<NetEvent> {
        let mut out = Vec::new();
        while let Ok(e) = self.events.try_recv() {
            out.push(e);
        }
        out
    }
}

async fn handle_conn(mut stream: TcpStream, policy: &NetPolicy, events: &UnboundedSender<NetEvent>) -> io::Result<()> {
    let line = match tokio::time::timeout(HEADER_READ_TIMEOUT, read_request_line(&mut stream)).await {
        Ok(Ok(Some(line))) => line,
        Ok(Ok(None)) | Err(_) => return Ok(()),
        Ok(Err(e)) => return Err(e),
    };

    let mut parts = line.trim_end().splitn(3, ' ');
    let (Some(method), Some(target), Some(_version)) = (parts.next(), parts.next(), parts.next()) else {
        return Ok(());
    };
    let is_connect = method.eq_ignore_ascii_case("CONNECT");
    let Some((host, port)) = target_host_port(method, target) else {
        stream.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").await?;
        return Ok(());
    };

    let decision = resolve_allowed(policy, &host, port).await;
    let (allowed, reason) = match &decision {
        Ok(_) => (true, "allowed".to_string()),
        Err(e) => (false, e.clone()),
    };
    let _ = events.send(NetEvent { host: host.clone(), port, allowed, reason });
    let Ok(addr) = decision else {
        stream.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").await?;
        return Ok(());
    };

    if is_connect {
        // Drain the rest of the CONNECT request (any headers, then the blank line that ends it) before the
        // tunnel starts: these are the proxy's own request metadata, not payload to forward upstream.
        loop {
            match tokio::time::timeout(HEADER_READ_TIMEOUT, read_request_line(&mut stream)).await {
                Ok(Ok(Some(l))) if l == "\r\n" || l == "\n" => break,
                Ok(Ok(Some(_))) => continue,
                _ => return Ok(()),
            }
        }
    }
    let mut upstream = TcpStream::connect(addr).await?;
    if is_connect {
        stream.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
    } else {
        // Plain HTTP: forward the request line; `copy_bidirectional` below reads everything after it
        // (headers, body, response) straight off the sockets in both directions.
        upstream.write_all(line.as_bytes()).await?;
    }
    tokio::io::copy_bidirectional(&mut stream, &mut upstream).await?;
    Ok(())
}

/// Reads one line (through `\n`, inclusive) directly off `stream`, capped at `MAX_REQUEST_LINE` bytes so a
/// client that never sends a newline cannot grow this process's memory without bound. `Ok(None)` means the
/// connection closed before a line arrived, or the cap was hit; either way the caller just drops it.
async fn read_request_line(stream: &mut TcpStream) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if line.len() >= MAX_REQUEST_LINE {
            return Ok(None);
        }
        if stream.read(&mut byte).await? == 0 {
            return Ok(None);
        }
        line.push(byte[0]);
        if byte[0] == b'\n' {
            return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
        }
    }
}

/// `CONNECT host:port` or an absolute-form `http://host[:port]/path` request line's authority.
fn target_host_port(method: &str, target: &str) -> Option<(String, u16)> {
    if method.eq_ignore_ascii_case("CONNECT") {
        let (h, p) = target.rsplit_once(':')?;
        return Some((h.to_string(), p.parse().ok()?));
    }
    let authority = target.strip_prefix("http://")?.split(['/', '?']).next().unwrap_or_default();
    match authority.rsplit_once(':') {
        Some((h, p)) => Some((h.to_string(), p.parse().ok()?)),
        None if !authority.is_empty() => Some((authority.to_string(), 80)),
        None => None,
    }
}

/// Checks the host against the allow-list, resolves it, then checks every candidate address against
/// `deny_private`, returning the first that passes.
async fn resolve_allowed(policy: &NetPolicy, host: &str, port: u16) -> Result<SocketAddr, String> {
    policy.allows(host, port)?;
    let addrs: Vec<SocketAddr> =
        tokio::net::lookup_host((host, port)).await.map_err(|e| format!("DNS lookup for {host} failed: {e}"))?.collect();
    if addrs.is_empty() {
        return Err(format!("{host} did not resolve"));
    }
    addrs
        .into_iter()
        .find(|a| !policy.deny_private || !is_private(a.ip()))
        .ok_or_else(|| format!("{host} resolves only to a private/loopback address, blocked by net_deny_private"))
}

#[cfg(test)]
#[path = "tests/netproxy.rs"]
mod tests;
