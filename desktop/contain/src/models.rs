//! Model servers on the person's network that one contained agent tool may
//! reach.
//!
//! A contained agent has no route out: its egress proxy reaches only listed
//! public hosts on port 443 over HTTPS. A model server on the person's own
//! network (an OpenAI-compatible server on another machine, plain HTTP on
//! its own port) is outside that on every count, so it gets a hole of its
//! own, as narrow as it can be:
//!
//! - one exact `host:port` per endpoint, approved by the person for this
//!   tool (the app keeps that decision behind the person's key);
//! - inside the container the endpoint is only a name, `<name>.chappa`,
//!   which resolves to a small relay container of its own that listens on
//!   that one port and hands each connection to the app with `MODEL
//!   <name>`; no address of the network is ever routable from inside;
//! - the app connects to exactly the approved host and port, resolving a
//!   name at connect time, and only while every address it resolves to is
//!   of the class the person approved: a private (LAN) address for a LAN
//!   server, a public one for a public server. A name approved as a LAN
//!   server that later resolves to a public address, or the other way
//!   round, is refused.
//!
//! Never allowed, whatever is approved: loopback (the person's own machine,
//! where the app's control surface listens), link-local (cloud metadata
//! services live there), unspecified, multicast, broadcast and reserved
//! addresses.

use std::net::{IpAddr, SocketAddr};

use serde::{Deserialize, Serialize};

pub use crate::host::Resolver;

/// The domain every endpoint's name lives under inside the container.
pub const ALIAS_DOMAIN: &str = "chappa";
/// The most endpoints one tool may have.
pub const MAX_ENDPOINTS: usize = 8;
/// The longest endpoint name.
pub const MAX_NAME: usize = 32;

/// Which addresses an endpoint was approved for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AddrClass {
    /// The person's own networks: 10/8, 172.16/12, 192.168/16, the shared
    /// address space 100.64/10 (overlay VPNs use it), IPv6 unique local.
    Private,
    /// Everything routable on the internet.
    Public,
}

impl AddrClass {
    pub fn word(self) -> &'static str {
        match self {
            AddrClass::Private => "private",
            AddrClass::Public => "public",
        }
    }
}

/// The class of `ip`, or `None` for an address no endpoint may have.
pub fn class_of(ip: IpAddr) -> Option<AddrClass> {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || o[0] == 0
                || o[0] >= 240
            {
                return None;
            }
            if v4.is_private() || (o[0] == 100 && (o[1] & 0xc0) == 64) {
                return Some(AddrClass::Private);
            }
            Some(AddrClass::Public)
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            if v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (first & 0xffc0) == 0xfe80
            {
                return None;
            }
            if (first & 0xfe00) == 0xfc00 {
                return Some(AddrClass::Private);
            }
            Some(AddrClass::Public)
        }
    }
}

/// One approved model server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelEndpoint {
    /// `[a-z0-9-]`: the endpoint is `<name>.chappa` inside the container.
    pub name: String,
    /// An IPv4 address or a host name, as the person wrote it.
    pub host: String,
    pub port: u16,
    /// The class the person approved (decided when it was approved).
    pub class: AddrClass,
}

impl ModelEndpoint {
    /// The name the agent reaches it by.
    pub fn alias(&self) -> String {
        alias(&self.name)
    }

    /// `host:port` as approved.
    pub fn target(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// The name an endpoint has inside the container.
pub fn alias(name: &str) -> String {
    format!("{name}.{ALIAS_DOMAIN}")
}

/// Why `name` cannot name an endpoint.
pub fn name_refusal(name: &str) -> Option<String> {
    let ok = !name.is_empty()
        && name.len() <= MAX_NAME
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    (!ok).then(|| {
        format!(
            "\"{name}\" cannot name a model server (a-z, 0-9 and -, at most {MAX_NAME}, \
             not starting or ending with -)"
        )
    })
}

/// Why `host` cannot be a model server's host: an IPv4 address or a host
/// name, never a URL, a port, `localhost` or one of the container's own
/// names.
pub fn host_refusal(host: &str) -> Option<String> {
    let lower = host.to_ascii_lowercase();
    let shaped = !host.is_empty()
        && host.len() <= 253
        && !host.starts_with(['-', '.'])
        && !host.ends_with(['-', '.'])
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
    if !shaped {
        return Some(format!(
            "\"{host}\" is not a host (write an IPv4 address like 192.168.1.20 or a name, \
             no scheme, port or path)"
        ));
    }
    let numeric = lower
        .rsplit('.')
        .next()
        .is_some_and(|last| last.chars().all(|c| c.is_ascii_digit()));
    if numeric && lower.parse::<std::net::Ipv4Addr>().is_err() {
        return Some(format!("\"{host}\" is not an IPv4 address"));
    }
    if lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(&format!(".{ALIAS_DOMAIN}"))
        || lower.contains("containers.internal")
        || lower.contains("docker.internal")
    {
        return Some(format!(
            "\"{host}\" names this computer or the container's own network; a model server \
             on this computer is not reachable from a contained agent"
        ));
    }
    None
}

/// The one class every address in `addrs` has, or why there is none.
pub fn classify(host: &str, addrs: &[SocketAddr]) -> Result<AddrClass, String> {
    let mut class = None;
    if addrs.is_empty() {
        return Err(format!("{host} did not resolve"));
    }
    for a in addrs {
        let Some(c) = class_of(a.ip()) else {
            return Err(format!(
                "{host} resolves to {}, which no model server may have (loopback, link-local \
                 and reserved addresses are never reached)",
                a.ip()
            ));
        };
        match class {
            None => class = Some(c),
            Some(seen) if seen != c => {
                return Err(format!(
                    "{host} resolves to both private and public addresses; approve an address \
                     instead of the name"
                ))
            }
            Some(_) => {}
        }
    }
    class.ok_or_else(|| format!("{host} did not resolve"))
}

/// Check one endpoint as the person asks for it and decide its class (a
/// name is resolved now).
pub fn approve(
    name: &str,
    host: &str,
    port: u16,
    resolve: &Resolver,
) -> Result<ModelEndpoint, String> {
    if let Some(why) = name_refusal(name) {
        return Err(why);
    }
    if let Some(why) = host_refusal(host) {
        return Err(why);
    }
    if port == 0 {
        return Err(format!("{host}: port 0 is not a port"));
    }
    let addrs = resolve(host, port).map_err(|e| format!("{host}: {e}"))?;
    let class = classify(host, &addrs)?;
    Ok(ModelEndpoint {
        name: name.to_owned(),
        host: host.to_ascii_lowercase(),
        port,
        class,
    })
}

/// Why a list of endpoints cannot be used together: too many, a name used
/// twice, an endpoint whose fields would be refused one by one.
pub fn list_refusal(list: &[ModelEndpoint]) -> Option<String> {
    if list.len() > MAX_ENDPOINTS {
        return Some(format!(
            "at most {MAX_ENDPOINTS} model servers per agent tool"
        ));
    }
    for (i, ep) in list.iter().enumerate() {
        if let Some(why) = name_refusal(&ep.name).or_else(|| host_refusal(&ep.host)) {
            return Some(why);
        }
        if ep.port == 0 {
            return Some(format!("{}: port 0 is not a port", ep.name));
        }
        if list[..i].iter().any(|o| o.name == ep.name) {
            return Some(format!("the name \"{}\" is used twice", ep.name));
        }
    }
    None
}

/// The addresses to connect to for `ep` now: resolved at connect time, and
/// only when every one of them is of the class the person approved.
pub fn addresses_for(ep: &ModelEndpoint, resolve: &Resolver) -> Result<Vec<SocketAddr>, String> {
    if let Some(why) = name_refusal(&ep.name).or_else(|| host_refusal(&ep.host)) {
        return Err(why);
    }
    let addrs = resolve(&ep.host, ep.port).map_err(|e| format!("{}: {e}", ep.host))?;
    let class = classify(&ep.host, &addrs)?;
    if class != ep.class {
        return Err(format!(
            "{} now resolves to a {} address but was approved as a {} model server",
            ep.host,
            class.word(),
            ep.class.word()
        ));
    }
    Ok(addrs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn fixed(addrs: &[&str]) -> Resolver {
        let addrs: Vec<IpAddr> = addrs.iter().map(|a| a.parse().unwrap()).collect();
        Arc::new(move |_h: &str, port: u16| {
            Ok(addrs.iter().map(|ip| SocketAddr::new(*ip, port)).collect())
        })
    }

    #[test]
    fn a_model_server_address_is_private_or_public_never_this_computer_or_link_local() {
        for (ip, class) in [
            ("10.20.0.5", Some(AddrClass::Private)),
            ("10.0.0.5", Some(AddrClass::Private)),
            ("172.20.1.1", Some(AddrClass::Private)),
            ("100.101.102.103", Some(AddrClass::Private)),
            ("fd12::1", Some(AddrClass::Private)),
            ("8.8.8.8", Some(AddrClass::Public)),
            ("2606:4700::1111", Some(AddrClass::Public)),
            ("127.0.0.1", None),
            ("127.8.8.8", None),
            ("::1", None),
            ("::ffff:127.0.0.1", None),
            ("169.254.169.254", None),
            ("fe80::1", None),
            ("0.0.0.0", None),
            ("255.255.255.255", None),
            ("224.0.0.1", None),
            ("192.0.2.1", None),
            ("240.0.0.1", None),
        ] {
            assert_eq!(class_of(ip.parse().unwrap()), class, "{ip}");
        }
    }

    #[test]
    fn a_model_server_is_approved_for_one_class_and_refused_when_its_name_moves() {
        let lan = approve("models", "10.20.0.5", 4000, &fixed(&["10.20.0.5"])).unwrap();
        assert_eq!(lan.class, AddrClass::Private);
        assert_eq!(lan.alias(), "models.chappa");
        // A name approved for the LAN...
        let named = approve("gpu", "gpu.lan", 8888, &fixed(&["10.20.0.6"])).unwrap();
        assert_eq!(named.class, AddrClass::Private);
        assert!(addresses_for(&named, &fixed(&["10.20.0.6"])).is_ok());
        // ...is refused when it later resolves to a public address, to
        // loopback, or to both classes at once.
        let moves: [&[&str]; 4] = [&["8.8.8.8"], &["127.0.0.1"], &["10.20.0.6", "8.8.8.8"], &[]];
        for moved in moves {
            assert!(addresses_for(&named, &fixed(moved)).is_err(), "{moved:?}");
        }
        // A name that is loopback or link-local from the start is never
        // approved; neither are this computer's names.
        assert!(approve("x", "evil.lan", 80, &fixed(&["127.0.0.1"])).is_err());
        assert!(approve("x", "meta.lan", 80, &fixed(&["169.254.169.254"])).is_err());
        for host in [
            "localhost",
            "host.containers.internal",
            "host.docker.internal",
            "models.chappa",
            "http://10.20.0.5",
            "10.20.0.5:4000",
            "192.168.4",
            "999.1.1.1",
            "",
        ] {
            assert!(
                approve("x", host, 80, &fixed(&["10.20.0.5"])).is_err(),
                "{host}"
            );
        }
        // Names: lowercase words only.
        let long = "a".repeat(MAX_NAME + 1);
        for bad in ["", "-a", "a-", "A", "a.b", "a_b", "a b", long.as_str()] {
            assert!(name_refusal(bad).is_some(), "{bad}");
        }
        assert!(approve("x", "10.20.0.5", 0, &fixed(&["10.20.0.5"])).is_err());
        // Negative control: a public server approved as public resolves.
        let public = approve("cloud", "models.example", 8000, &fixed(&["8.8.8.8"])).unwrap();
        assert_eq!(public.class, AddrClass::Public);
        assert!(addresses_for(&public, &fixed(&["8.8.4.4"])).is_ok());
        assert!(addresses_for(&public, &fixed(&["10.0.0.1"])).is_err());
    }

    #[test]
    fn a_list_of_model_servers_has_unique_names_and_a_limit() {
        let ep = |n: &str| ModelEndpoint {
            name: n.into(),
            host: "10.20.0.5".into(),
            port: 4000,
            class: AddrClass::Private,
        };
        assert!(list_refusal(&[ep("a"), ep("b")]).is_none());
        assert!(list_refusal(&[ep("a"), ep("a")]).is_some());
        let many: Vec<ModelEndpoint> = (0..=MAX_ENDPOINTS).map(|i| ep(&format!("m{i}"))).collect();
        assert!(list_refusal(&many).is_some());
        let mut bad = ep("a");
        bad.host = "localhost".into();
        assert!(list_refusal(&[bad]).is_some());
    }
}
