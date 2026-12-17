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
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;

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
/// equivalents. Checked against the address actually dialed, so DNS rebinding cannot bypass it.
pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_link_local()
                || v4.is_private()
                || v4.is_broadcast()
                || v4.is_unspecified()
                || v4 == Ipv4Addr::new(169, 254, 169, 254)
                || (v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_private(IpAddr::V4(v4));
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || (v6.segments()[0] & 0xfe00) == 0xfc00 // fc00::/7, unique local
                || (v6.segments()[0] & 0xffc0) == 0xfe80 // fe80::/10, link-local
        }
    }
}

pub struct NetProxy {
    pub port: u16,
    events: UnboundedReceiver<NetEvent>,
    handle: JoinHandle<()>,
}

impl Drop for NetProxy {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl NetProxy {
    /// Starts the proxy on an ephemeral loopback port and returns it.
    pub async fn start(policy: NetPolicy) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let policy = Arc::new(policy);
        let (tx, events) = mpsc::unbounded_channel();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { break };
                let policy = policy.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    let _ = handle_conn(stream, &policy, &tx).await;
                });
            }
        });
        Ok(Self { port, events, handle })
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

async fn handle_conn(stream: TcpStream, policy: &NetPolicy, events: &UnboundedSender<NetEvent>) -> io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).await? == 0 {
        return Ok(());
    }
    let buffered = reader.buffer().to_vec();
    let mut stream = reader.into_inner();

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

    let mut upstream = TcpStream::connect(addr).await?;
    if is_connect {
        stream.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
    } else {
        // Plain HTTP: forward the request line and whatever headers were already buffered as-is.
        upstream.write_all(line.as_bytes()).await?;
        if !buffered.is_empty() {
            upstream.write_all(&buffered).await?;
        }
    }
    tokio::io::copy_bidirectional(&mut stream, &mut upstream).await?;
    Ok(())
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
