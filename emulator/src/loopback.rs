//! The emulator has no authentication, so it is only reachable from this
//! machine: listeners bind loopback addresses, and HTTP requests that a web
//! page could forge are refused.

use std::io::{self, ErrorKind};
use std::net::{SocketAddr, ToSocketAddrs};

/// The addresses `addr` resolves to, if every one of them is loopback.
///
/// # Errors
///
/// If `addr` does not resolve or names a non-loopback address.
pub fn resolve(addr: impl ToSocketAddrs) -> io::Result<Vec<SocketAddr>> {
    let addrs: Vec<SocketAddr> = addr.to_socket_addrs()?.collect();
    if addrs.is_empty() || addrs.iter().any(|a| !a.ip().is_loopback()) {
        return Err(io::Error::new(ErrorKind::InvalidInput, "only loopback listen addresses are allowed"));
    }
    Ok(addrs)
}

/// Whether an `Origin` header value is a page served from this machine.
#[must_use]
pub fn is_loopback_origin(origin: &str) -> bool {
    let authority = origin.strip_prefix("http://").or_else(|| origin.strip_prefix("https://"));
    authority.is_some_and(|a| has_host(a, &["127.0.0.1", "localhost", "[::1]"]))
}

/// Whether a `Host` header value names this machine, which a rebound DNS name
/// does not.
#[must_use]
pub fn is_loopback_host(host: &str) -> bool {
    has_host(host, &["127.0.0.1", "localhost"])
}

/// Whether `authority` is one of `hosts`, with or without a port.
fn has_host(authority: &str, hosts: &[&str]) -> bool {
    hosts.iter().any(|host| {
        authority.strip_prefix(host).is_some_and(|rest| {
            rest.is_empty() || rest.strip_prefix(':').is_some_and(|port| port.parse::<u16>().is_ok())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_machine_passes() {
        for host in ["127.0.0.1", "127.0.0.1:8080", "localhost:1"] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in ["evil.test", "localhost.evil.test", "127.0.0.1.evil.test:80", "localhost:evil", "0.0.0.0:8080", ""] {
            assert!(!is_loopback_host(host), "{host}");
        }
        assert!(is_loopback_origin("http://localhost:4200"));
        assert!(is_loopback_origin("https://[::1]"));
        for origin in ["null", "http://evil.test", "http://localhost.evil.test", "http://localhost@evil.test", "localhost"] {
            assert!(!is_loopback_origin(origin), "{origin}");
        }
    }

    #[test]
    fn only_loopback_addresses_resolve() {
        assert!(resolve("127.0.0.1:0").is_ok());
        assert!(resolve("[::1]:0").is_ok());
        for addr in ["0.0.0.0:0", "[::]:0", "192.0.2.1:80"] {
            assert!(resolve(addr).is_err(), "{addr}");
        }
    }
}
