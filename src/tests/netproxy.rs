use super::*;
use crate::config::NetAllow;
use std::net::{Ipv4Addr, Ipv6Addr};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn rule(host: &str) -> NetAllow {
    NetAllow::Host(host.to_string())
}

fn rule_ports(host: &str, ports: &[u16]) -> NetAllow {
    NetAllow::Rule { host: host.to_string(), ports: ports.to_vec() }
}

#[test]
fn exact_and_wildcard_host_matching() {
    let policy = NetPolicy {
        allow: vec![rule("api.github.com"), rule("*.wikipedia.org"), rule_ports("pypi.org", &[443])],
        deny_private: true,
    };
    assert!(policy.allows("api.github.com", 443).is_ok());
    assert!(policy.allows("API.GitHub.com", 443).is_ok(), "host match is case-insensitive");
    assert!(policy.allows("evil.com", 443).is_err());

    assert!(policy.allows("en.wikipedia.org", 443).is_ok(), "subdomain matches the wildcard");
    assert!(policy.allows("wikipedia.org", 443).is_err(), "the wildcard does not also match the bare domain");
    assert!(policy.allows("evilwikipedia.org", 443).is_err(), "no dot boundary: must not match as a suffix");

    assert!(policy.allows("pypi.org", 443).is_ok());
    assert!(policy.allows("pypi.org", 80).is_err(), "pypi.org is listed with ports: [443] only");
}

#[test]
fn private_and_loopback_addresses_are_blocked() {
    for ip in [
        "127.0.0.1",
        "10.1.2.3",
        "172.16.0.1",
        "192.168.1.1",
        "169.254.169.254",
        "169.254.1.1",
        "100.64.0.1",
        "0.0.0.0",
        "0.1.2.3",     // 0.0.0.0/8, not just the single unspecified address
        "240.0.0.1",   // 240.0.0.0/4, reserved
        "224.0.0.1",   // multicast
        "198.18.0.1",  // 198.18.0.0/15, benchmarking
    ] {
        assert!(is_private(ip.parse().unwrap()), "{ip} should be private");
    }
    for ip in ["8.8.8.8", "1.1.1.1", "93.184.216.34"] {
        assert!(!is_private(ip.parse().unwrap()), "{ip} should not be private");
    }
    assert!(is_private(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    assert!(is_private(IpAddr::V6("fc00::1".parse().unwrap())), "unique local");
    assert!(is_private(IpAddr::V6("fe80::1".parse().unwrap())), "link-local");
    assert!(is_private(IpAddr::V6("fec0::1".parse().unwrap())), "deprecated site-local");
    assert!(is_private(IpAddr::V6("ff02::1".parse().unwrap())), "multicast");
    assert!(!is_private(IpAddr::V6("2001:4860:4860::8888".parse().unwrap())), "public IPv6 (Google DNS)");
    // ::ffff:127.0.0.1, an IPv4 address mapped into IPv6, must be caught via the embedded address.
    assert!(is_private(IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped())));
    // ::7f00:1, the deprecated IPv4-compatible form of 127.0.0.1.
    assert!(is_private(IpAddr::V6("::127.0.0.1".parse().unwrap())), "IPv4-compatible");
    // 2002:7f00:0001::, 6to4 embedding 127.0.0.1.
    assert!(is_private(IpAddr::V6("2002:7f00:1::".parse().unwrap())), "6to4 embedding a private address");
    assert!(!is_private(IpAddr::V6("2002:0808:0808::".parse().unwrap())), "6to4 embedding a public address");
    // 64:ff9b::/32 (NAT64, both the well-known /96 and RFC 8215 local-use prefixes) and Teredo (2001::/32)
    // are refused outright, regardless of what they embed: both exist to reach a locally-configured or
    // tunneled host, so there is no address within either range safe to let a sandboxed child dial.
    assert!(is_private(IpAddr::V6("64:ff9b::7f00:1".parse().unwrap())), "NAT64 well-known prefix");
    assert!(is_private(IpAddr::V6("64:ff9b::808:808".parse().unwrap())), "NAT64 well-known prefix, public-looking payload");
    assert!(is_private(IpAddr::V6("64:ff9b:1::1".parse().unwrap())), "NAT64 RFC 8215 local-use prefix");
    assert!(is_private(IpAddr::V6("2001::1".parse().unwrap())), "Teredo");
    assert!(!is_private(IpAddr::V6("2001:db8::1".parse().unwrap())), "2001:db8::/32 is documentation-only, not Teredo");
}

#[test]
fn request_line_parsing() {
    assert_eq!(target_host_port("CONNECT", "example.com:443"), Some(("example.com".into(), 443)));
    assert_eq!(target_host_port("connect", "example.com:8080"), Some(("example.com".into(), 8080)), "method is case-insensitive");
    assert_eq!(target_host_port("CONNECT", "no-port"), None);
    assert_eq!(target_host_port("GET", "http://example.com/path?x=1"), Some(("example.com".into(), 80)));
    assert_eq!(target_host_port("GET", "http://example.com:8080/path"), Some(("example.com".into(), 8080)));
    assert_eq!(target_host_port("GET", "/relative/path"), None, "only absolute-form requests are proxied");
}

/// A minimal TCP echo server standing in for the real destination the proxy dials.
async fn echo_server() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            if let Ok(n) = s.read(&mut buf).await {
                let _ = s.write_all(&buf[..n]).await;
            }
        }
    });
    (port, handle)
}

#[tokio::test]
async fn connect_to_an_allowed_host_tunnels_bytes_both_ways() {
    let (echo_port, _server) = echo_server().await;
    let policy = NetPolicy { allow: vec![rule_ports("127.0.0.1", &[echo_port])], deny_private: false };
    let mut proxy = NetProxy::start(policy).await.unwrap();

    let mut client = TcpStream::connect(("127.0.0.1", proxy.port)).await.unwrap();
    client.write_all(format!("CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\n\r\n").as_bytes()).await.unwrap();
    let mut resp = [0u8; 64];
    let n = client.read(&mut resp).await.unwrap();
    assert!(String::from_utf8_lossy(&resp[..n]).starts_with("HTTP/1.1 200"), "{:?}", &resp[..n]);

    client.write_all(b"hello").await.unwrap();
    let mut echoed = [0u8; 5];
    client.read_exact(&mut echoed).await.unwrap();
    assert_eq!(&echoed, b"hello");

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let events = proxy.drain_events();
    assert_eq!(events.len(), 1);
    assert!(events[0].allowed, "{events:?}");
    assert_eq!(events[0].port, echo_port);
}

#[tokio::test]
async fn connect_to_a_host_not_on_the_allow_list_is_refused() {
    let (echo_port, _server) = echo_server().await;
    let policy = NetPolicy { allow: vec![rule("api.github.com")], deny_private: false };
    let mut proxy = NetProxy::start(policy).await.unwrap();

    let mut client = TcpStream::connect(("127.0.0.1", proxy.port)).await.unwrap();
    client.write_all(format!("CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\n\r\n").as_bytes()).await.unwrap();
    let mut resp = [0u8; 64];
    let n = client.read(&mut resp).await.unwrap();
    assert!(String::from_utf8_lossy(&resp[..n]).starts_with("HTTP/1.1 403"), "{:?}", &resp[..n]);

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let events = proxy.drain_events();
    assert_eq!(events.len(), 1);
    assert!(!events[0].allowed);
}

#[tokio::test]
async fn deny_private_blocks_an_allow_listed_host_that_resolves_to_a_loopback_address() {
    let (echo_port, _server) = echo_server().await;
    // The host is on the allow-list, but it resolves to 127.0.0.1, which `deny_private` must still catch.
    let policy = NetPolicy { allow: vec![rule_ports("localhost", &[echo_port])], deny_private: true };
    let proxy = NetProxy::start(policy).await.unwrap();

    let mut client = TcpStream::connect(("127.0.0.1", proxy.port)).await.unwrap();
    client.write_all(format!("CONNECT localhost:{echo_port} HTTP/1.1\r\n\r\n").as_bytes()).await.unwrap();
    let mut resp = [0u8; 64];
    let n = client.read(&mut resp).await.unwrap();
    assert!(String::from_utf8_lossy(&resp[..n]).starts_with("HTTP/1.1 403"), "{:?}", &resp[..n]);
}

#[tokio::test]
async fn dropping_the_proxy_aborts_an_established_tunnel() {
    let (echo_port, _server) = echo_server().await;
    let policy = NetPolicy { allow: vec![rule_ports("127.0.0.1", &[echo_port])], deny_private: false };
    let proxy = NetProxy::start(policy).await.unwrap();

    let mut client = TcpStream::connect(("127.0.0.1", proxy.port)).await.unwrap();
    client.write_all(format!("CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\n\r\n").as_bytes()).await.unwrap();
    let mut resp = [0u8; 64];
    let n = client.read(&mut resp).await.unwrap();
    assert!(String::from_utf8_lossy(&resp[..n]).starts_with("HTTP/1.1 200"), "{:?}", &resp[..n]);

    // Dropping the proxy must abort the still-running copy_bidirectional task for this tunnel too, not
    // just stop the accept loop: the client's end of the connection should close shortly after.
    drop(proxy);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let mut buf = [0u8; 8];
    assert_eq!(client.read(&mut buf).await.unwrap(), 0, "connection should be closed once the proxy is dropped");
}

#[tokio::test]
async fn dropping_the_proxy_stops_accepting_connections() {
    let policy = NetPolicy::default();
    let proxy = NetProxy::start(policy).await.unwrap();
    let port = proxy.port;
    drop(proxy);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err(), "the listener should be gone");
}
