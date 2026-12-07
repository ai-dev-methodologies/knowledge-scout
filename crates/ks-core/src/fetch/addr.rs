//! Only public addresses are fetched (no SSRF into this machine or its network).
//!
//! The http fetcher's agent resolves names through [`GuardedResolver`]: every address a host name resolves to is
//! checked, and one non-public address refuses the host. ureq connects only to the addresses the resolver returned,
//! so the checked addresses are the ones used (no second lookup, no DNS-rebinding window). IP literals are also
//! checked before a request is booked ([`literal_refusal`]), so they cost no limiter slot and no connection.
//!
//! The test switch (`collect.allow_http`, off by default) lets exactly the literal host `127.0.0.1` through, for the
//! in-process test server; `localhost`, `[::1]`, `127.0.0.2`, `[::ffff:127.0.0.1]` and the rest stay refused.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::NextTimeout;

/// The words every refusal carries (callers tell a refusal from a transport error by the error kind).
pub const REFUSED: &str = "not a public address";

/// Why `ip` may not be fetched, or None for a public address.
pub fn refused_ip(ip: IpAddr) -> Option<&'static str> {
    match ip {
        IpAddr::V4(v4) => refused_v4(v4),
        IpAddr::V6(v6) => refused_v6(v6),
    }
}

fn refused_v4(ip: Ipv4Addr) -> Option<&'static str> {
    let [a, b, c, _] = ip.octets();
    Some(match (a, b, c) {
        _ if ip.is_unspecified() || a == 0 => "unspecified",
        _ if ip.is_loopback() => "loopback",
        _ if ip.is_private() => "private",
        _ if ip.is_link_local() => "link-local",
        (100, 64..=127, _) => "shared (CGNAT)",
        (192, 0, 0) => "IETF protocol assignments",
        (192, 0, 2) | (198, 51, 100) | (203, 0, 113) => "documentation",
        (198, 18..=19, _) => "benchmarking",
        _ if ip.is_multicast() => "multicast",
        _ if a >= 240 => "reserved or broadcast",
        _ => return None,
    })
}

fn refused_v6(ip: Ipv6Addr) -> Option<&'static str> {
    let s = ip.segments();
    // addresses that carry an IPv4 address: judged by that address
    if let Some(v4) = ip.to_ipv4_mapped() {
        return refused_v4(v4);
    }
    let embedded = |hi: u16, lo: u16| Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
    Some(match s {
        _ if ip.is_unspecified() => "unspecified",
        _ if ip.is_loopback() => "loopback",
        // ::a.b.c.d (IPv4-compatible, deprecated) and the rest of ::/96
        [0, 0, 0, 0, 0, 0, _, _] => "IPv4-compatible",
        // NAT64 64:ff9b::/96 and 6to4 2002::/16 reach the IPv4 address inside
        [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] => return refused_v4(embedded(hi, lo)),
        [0x2002, hi, lo, ..] => return refused_v4(embedded(hi, lo)),
        [x, ..] if x & 0xfe00 == 0xfc00 => "unique-local",
        [x, ..] if x & 0xffc0 == 0xfe80 => "link-local",
        [x, ..] if x & 0xffc0 == 0xfec0 => "site-local",
        [x, ..] if x & 0xff00 == 0xff00 => "multicast",
        [0x2001, 0xdb8, ..] => "documentation",
        [0x100, 0, 0, 0, ..] => "discard-only",
        _ => return None,
    })
}

/// `host` is the URL's host as written (`127.0.0.1`, `[::1]`, `example.com`). With the test switch, only the
/// literal `127.0.0.1` is let through.
fn allowed_for_tests(host: &str, ip: IpAddr, test_loopback: bool) -> bool {
    test_loopback && host == "127.0.0.1" && ip == IpAddr::V4(Ipv4Addr::LOCALHOST)
}

/// The refusal for an IP-literal host, before anything is booked or connected. Names are left to the resolver.
pub fn literal_refusal(u: &url::Url, test_loopback: bool) -> Option<String> {
    let ip = match u.host()? {
        url::Host::Ipv4(v4) => IpAddr::V4(v4),
        url::Host::Ipv6(v6) => IpAddr::V6(v6),
        url::Host::Domain(_) => return None,
    };
    let host = u.host_str().unwrap_or("");
    let why = refused_ip(ip)?;
    (!allowed_for_tests(host, ip, test_loopback)).then(|| format!("{host}: {REFUSED} ({why} {ip})"))
}

/// The resolver of the http fetcher's agent: the default lookup, then every address is checked.
#[derive(Debug)]
pub struct GuardedResolver {
    pub inner: DefaultResolver,
    pub test_loopback: bool,
}

impl Resolver for GuardedResolver {
    fn resolve(&self, uri: &ureq::http::Uri, config: &ureq::config::Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let addrs = self.inner.resolve(uri, config, timeout)?;
        let host = uri.host().unwrap_or("");
        for a in addrs.iter() {
            if let Some(why) = refused_ip(a.ip()).filter(|_| !allowed_for_tests(host, a.ip(), self.test_loopback)) {
                let msg = format!("{host}: {REFUSED} ({why} {})", a.ip());
                return Err(ureq::Error::Io(std::io::Error::new(std::io::ErrorKind::PermissionDenied, msg)));
            }
        }
        Ok(addrs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_public_addresses_of_both_families_are_refused_and_public_ones_pass() {
        for a in [
            "0.0.0.0",
            "0.1.2.3",
            "127.0.0.1",
            "127.9.9.9",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.255",
            "192.0.0.8",
            "192.0.2.1",
            "198.18.0.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
            "::127.0.0.1",
            "64:ff9b::a00:1",
            "2002:a00:1::",
            "2002:7f00:1::",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "febf::1",
            "fec0::1",
            "ff02::1",
            "2001:db8::1",
            "100::1",
        ] {
            assert!(refused_ip(a.parse().unwrap()).is_some(), "{a} must be refused");
        }
        for a in ["8.8.8.8", "1.1.1.1", "172.32.0.1", "100.128.0.1", "192.169.0.1", "2606:4700::1111", "::ffff:8.8.8.8", "64:ff9b::808:808", "2002:808:808::", "2a00:1450::1"] {
            assert!(refused_ip(a.parse().unwrap()).is_none(), "{a} is public");
        }
    }

    #[test]
    fn the_test_switch_lets_only_the_literal_127_0_0_1_through() {
        let u = |s: &str| url::Url::parse(s).unwrap();
        assert!(literal_refusal(&u("http://127.0.0.1:8080/"), true).is_none());
        assert!(literal_refusal(&u("http://127.0.0.1:8080/"), false).is_some(), "off: refused");
        for s in ["http://127.0.0.2/", "http://[::1]/", "http://[::ffff:127.0.0.1]/", "http://0.0.0.0/", "http://10.0.0.1/"] {
            assert!(literal_refusal(&u(s), true).is_some(), "{s}");
        }
        assert!(literal_refusal(&u("https://example.com/"), false).is_none(), "names are the resolver's");
        assert!(literal_refusal(&u("https://8.8.8.8/"), false).is_none());
    }
}
