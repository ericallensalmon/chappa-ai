//! Podman on the host: whether it is there, and where containers run in a
//! machine VM (Windows), which machine, in what state, and how the VM
//! reaches the host.
//!
//! The parsing here is pure (it reads the JSON `podman machine list` and
//! `podman machine inspect` print), so it is tested on every OS; running
//! the commands is the app's part.
//!
//! How the gateway reaches the app from inside the VM ([`Reach`]):
//!
//! - **WSL2 with its default NAT networking**: the VM's default route
//!   points at the host's address on the WSL virtual switch. The app
//!   listens on exactly that address (not reachable from the LAN) and the
//!   gateway dials it;
//! - **a gvproxy machine** (Hyper-V, or WSL with user-mode networking):
//!   `192.168.127.254` inside the VM is the host's loopback, so the app
//!   listens on `127.0.0.1` and the gateway dials that address;
//! - **Linux** (the TCP link is tested there): `host.containers.internal`
//!   inside a rootless container is the host's primary address, which the
//!   app listens on.
//!
//! WSL's mirrored networking is not one of these: its default route is the
//! LAN's router, which is not an address of the host, so listening there
//! fails and the launch says so.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};

use serde_json::Value;

/// The gvproxy address that is the host's loopback inside the machine.
pub const GVPROXY_HOST: Ipv4Addr = Ipv4Addr::new(192, 168, 127, 254);
/// The name a rootless container on Linux reaches the host by.
pub const LINUX_HOST_ALIAS: &str = "host.containers.internal";

/// One podman machine, as far as the launch cares.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Machine {
    pub name: String,
    pub default: bool,
    pub running: bool,
    pub starting: bool,
    /// `wsl`, `hyperv`, `applehv`, `qemu`…
    pub vm_type: String,
    pub user_mode_networking: bool,
    /// From `inspect` only; `None` until it was read.
    pub rootful: Option<bool>,
}

/// What a contained launch can do with podman now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineState {
    /// No podman program (or it would not start).
    Missing(String),
    /// Podman is there but did not answer as expected.
    Error(String),
    /// Podman is there, but no machine was created (`podman machine init`).
    NoMachine,
    /// The machine exists but is not running (`podman machine start`).
    Stopped(String),
    /// The machine is starting.
    Starting(String),
    /// The machine runs its containers as root: refused, a container that
    /// escapes would be root in the VM that holds every drive.
    Rootful(String),
    /// Ready: the machine's name (none on Linux, where there is no VM).
    Ready(Option<Machine>),
}

impl EngineState {
    /// A short word for the settings page.
    pub fn word(&self) -> &'static str {
        match self {
            EngineState::Missing(_) => "missing",
            EngineState::Error(_) => "error",
            EngineState::NoMachine => "no-machine",
            EngineState::Stopped(_) => "stopped",
            EngineState::Starting(_) => "starting",
            EngineState::Rootful(_) => "rootful",
            EngineState::Ready(_) => "ready",
        }
    }

    /// One sentence for the person.
    pub fn say(&self) -> String {
        match self {
            EngineState::Missing(why) => format!(
                "Podman was not found ({why}). Install Podman Desktop or the podman CLI, then \
                 create a machine with `podman machine init`."
            ),
            EngineState::Error(why) => format!("Podman did not answer as expected: {why}"),
            EngineState::NoMachine => "Podman is installed but has no machine yet: create one \
                with `podman machine init` (or in Podman Desktop)."
                .into(),
            EngineState::Stopped(m) => format!("The podman machine {m} is stopped."),
            EngineState::Starting(m) => format!("The podman machine {m} is starting."),
            EngineState::Rootful(m) => format!(
                "The podman machine {m} runs containers as root; contained agents need a \
                 rootless machine: `podman machine stop {m}`, `podman machine set --rootful=false \
                 {m}`, then start it again."
            ),
            EngineState::Ready(Some(m)) => format!("The podman machine {} is running.", m.name),
            EngineState::Ready(None) => "Podman is ready.".into(),
        }
    }
}

fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_owned()
}

/// The machines `podman machine list --format json` printed.
pub fn parse_list(json: &str) -> Result<Vec<Machine>, String> {
    let v: Value = serde_json::from_str(json.trim())
        .map_err(|e| format!("podman machine list printed something unexpected: {e}"))?;
    let Some(list) = v.as_array() else {
        return Err("podman machine list printed no list".into());
    };
    Ok(list
        .iter()
        .map(|m| Machine {
            // The table marks the default with `*`; the JSON should not,
            // but a name never ends in one.
            name: text(m, "Name").trim_end_matches('*').to_owned(),
            default: flag(m, "Default"),
            running: flag(m, "Running"),
            starting: flag(m, "Starting"),
            vm_type: text(m, "VMType").to_ascii_lowercase(),
            user_mode_networking: flag(m, "UserModeNetworking"),
            rootful: None,
        })
        .filter(|m| !m.name.is_empty())
        .collect())
}

/// Fill in what `podman machine inspect <name>` printed (a one-element
/// list): rootful, the networking mode, the state.
pub fn apply_inspect(machine: &mut Machine, json: &str) -> Result<(), String> {
    let v: Value = serde_json::from_str(json.trim())
        .map_err(|e| format!("podman machine inspect printed something unexpected: {e}"))?;
    let one = match &v {
        Value::Array(a) => a
            .iter()
            .find(|m| text(m, "Name") == machine.name)
            .or_else(|| a.first()),
        Value::Object(_) => Some(&v),
        _ => None,
    }
    .ok_or("podman machine inspect printed no machine")?;
    machine.rootful = Some(flag(one, "Rootful"));
    if one.get("UserModeNetworking").is_some() {
        machine.user_mode_networking = flag(one, "UserModeNetworking");
    }
    match text(one, "State").to_ascii_lowercase().as_str() {
        "running" => {
            machine.running = true;
            machine.starting = false;
        }
        "starting" => {
            machine.running = false;
            machine.starting = true;
        }
        "stopped" => {
            machine.running = false;
            machine.starting = false;
        }
        _ => {}
    }
    Ok(())
}

/// The machine podman uses: the default one, else the only one.
pub fn pick(machines: &[Machine]) -> Option<&Machine> {
    machines
        .iter()
        .find(|m| m.default)
        .or_else(|| (machines.len() == 1).then(|| &machines[0]))
}

/// The state for `machine` (inspected, or not).
pub fn state_of(machine: Option<&Machine>) -> EngineState {
    let Some(m) = machine else {
        return EngineState::NoMachine;
    };
    if m.starting {
        return EngineState::Starting(m.name.clone());
    }
    if !m.running {
        return EngineState::Stopped(m.name.clone());
    }
    // Unknown counts as rootful: the safe reading.
    if m.rootful != Some(false) {
        return EngineState::Rootful(m.name.clone());
    }
    EngineState::Ready(Some(m.clone()))
}

/// How the VM reaches the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// WSL NAT: the VM's default gateway is the host's address.
    Nat,
    /// gvproxy: [`GVPROXY_HOST`] is the host's loopback.
    HostLoopback,
}

pub fn reach_of(m: &Machine) -> Reach {
    if m.vm_type == "wsl" && !m.user_mode_networking {
        Reach::Nat
    } else {
        Reach::HostLoopback
    }
}

/// The default gateway in `ip -4 route show default` output.
pub fn default_gateway(ip_route: &str) -> Option<Ipv4Addr> {
    ip_route.lines().find_map(|l| {
        let mut w = l.split_whitespace();
        (w.next()? == "default" && w.next()? == "via")
            .then(|| w.next()?.parse().ok())
            .flatten()
    })
}

/// Where the app listens and what the gateway dials (the port is the
/// listener's).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenAt {
    pub bind: IpAddr,
    pub dial: String,
}

fn narrow(ip: IpAddr) -> bool {
    !ip.is_unspecified() && !ip.is_multicast()
}

/// Where to listen for a machine reached as `reach`; `gateway` is the VM's
/// default gateway (needed for NAT). Never every interface.
pub fn listen_at(reach: Reach, gateway: Option<Ipv4Addr>) -> Result<ListenAt, String> {
    match reach {
        Reach::HostLoopback => Ok(ListenAt {
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            dial: GVPROXY_HOST.to_string(),
        }),
        Reach::Nat => {
            let gw = gateway.ok_or(
                "the podman machine's route to the host was not found (`ip route` inside it \
                 named no default gateway)",
            )?;
            if !narrow(IpAddr::V4(gw)) || gw.is_loopback() {
                return Err(format!(
                    "the podman machine's default gateway {gw} is not an address the host can \
                     listen on alone"
                ));
            }
            Ok(ListenAt {
                bind: IpAddr::V4(gw),
                dial: gw.to_string(),
            })
        }
    }
}

/// Where to listen on a Linux host: its primary address (what
/// `host.containers.internal` stands for in a rootless container).
pub fn linux_listen_at(primary: Option<IpAddr>) -> Result<ListenAt, String> {
    match primary {
        Some(ip) if narrow(ip) && !ip.is_loopback() => Ok(ListenAt {
            bind: ip,
            dial: LINUX_HOST_ALIAS.into(),
        }),
        _ => Err("this host has no address its containers reach it by".into()),
    }
}

/// The address this host sends from towards the internet (no packet is
/// sent: a UDP socket is only connected).
pub fn primary_address() -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    Some(s.local_addr().ok()?.ip())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Shaped like podman 5.x output on Windows (`podman machine list
    // --format json`, `podman machine inspect`), trimmed to the fields a
    // launch reads plus a few beside them.
    const LIST_RUNNING: &str = r#"[
      {
        "Name": "podman-machine-default",
        "Default": true,
        "Created": "2026-11-30T09:12:44.1234567+01:00",
        "Running": true,
        "Starting": false,
        "LastUp": "2026-12-03T08:01:02.5+01:00",
        "Stream": "",
        "VMType": "wsl",
        "CPUs": 8,
        "Memory": "2147483648",
        "DiskSize": "107374182400",
        "Port": 51234,
        "RemoteUsername": "user",
        "IdentityPath": "C:\\Users\\p\\.local\\share\\containers\\podman\\machine\\machine",
        "UserModeNetworking": false
      },
      {
        "Name": "spare",
        "Default": false,
        "Running": false,
        "Starting": false,
        "VMType": "wsl",
        "UserModeNetworking": true
      }
    ]"#;
    const LIST_STOPPED: &str = r#"[{"Name":"podman-machine-default","Default":true,"Running":false,"Starting":false,"VMType":"wsl","UserModeNetworking":false}]"#;
    const INSPECT_ROOTLESS: &str = r#"[
      {
        "ConfigDir": {"Path": "C:\\Users\\p\\.config\\containers\\podman\\machine\\wsl"},
        "ConnectionInfo": {
          "PodmanSocket": null,
          "PodmanPipe": {"Path": "\\\\.\\pipe\\podman-machine-default"}
        },
        "Created": "2026-11-30T09:12:44.1234567+01:00",
        "LastUp": "2026-12-03T08:01:02.5+01:00",
        "Name": "podman-machine-default",
        "Resources": {"CPUs": 8, "DiskSize": 100, "Memory": 2048, "USBs": []},
        "SSHConfig": {"IdentityPath": "C:\\Users\\p\\.local\\share\\containers\\podman\\machine\\machine", "Port": 51234, "RemoteUsername": "user"},
        "State": "running",
        "UserModeNetworking": false,
        "Rootful": false,
        "Rosetta": false
      }
    ]"#;

    #[test]
    fn the_podman_state_is_read_from_the_machine_list_and_inspect() {
        // No machine at all.
        assert_eq!(parse_list("[]\n").unwrap(), vec![]);
        assert_eq!(state_of(pick(&[])), EngineState::NoMachine);
        // The default machine running, rootless: ready, NAT.
        let list = parse_list(LIST_RUNNING).unwrap();
        assert_eq!(list.len(), 2);
        let mut m = pick(&list).unwrap().clone();
        assert_eq!(m.name, "podman-machine-default");
        // Not yet inspected: rootful unknown counts as rootful.
        assert_eq!(state_of(Some(&m)).word(), "rootful");
        apply_inspect(&mut m, INSPECT_ROOTLESS).unwrap();
        assert_eq!(m.rootful, Some(false));
        assert_eq!(state_of(Some(&m)).word(), "ready");
        assert_eq!(reach_of(&m), Reach::Nat);
        // The same machine rootful: refused.
        let rootful = INSPECT_ROOTLESS.replace("\"Rootful\": false", "\"Rootful\": true");
        apply_inspect(&mut m, &rootful).unwrap();
        assert_eq!(
            state_of(Some(&m)),
            EngineState::Rootful("podman-machine-default".into())
        );
        // Stopped, and starting.
        let mut m = pick(&parse_list(LIST_STOPPED).unwrap()).unwrap().clone();
        assert_eq!(state_of(Some(&m)).word(), "stopped");
        let starting =
            INSPECT_ROOTLESS.replace("\"State\": \"running\"", "\"State\": \"starting\"");
        apply_inspect(&mut m, &starting).unwrap();
        assert_eq!(state_of(Some(&m)).word(), "starting");
        // User-mode networking and Hyper-V reach the host through gvproxy.
        let spare = &parse_list(LIST_RUNNING).unwrap()[1];
        assert_eq!(reach_of(spare), Reach::HostLoopback);
        let hv = Machine {
            vm_type: "hyperv".into(),
            ..Machine::default()
        };
        assert_eq!(reach_of(&hv), Reach::HostLoopback);
        // Several machines and none the default: none picked.
        let two =
            parse_list(&LIST_RUNNING.replace("\"Default\": true", "\"Default\": false")).unwrap();
        assert_eq!(pick(&two), None);
        // Not JSON: an error, not a state.
        assert!(parse_list("Error: cannot connect").is_err());
    }

    #[test]
    fn the_link_is_bound_to_the_address_the_vm_reaches_never_every_interface() {
        let route = "default via 172.20.80.1 dev eth0 proto kernel\n\
                     172.20.80.0/20 dev eth0 proto kernel scope link src 172.20.86.4\n";
        let gw = default_gateway(route);
        assert_eq!(gw, Some(Ipv4Addr::new(172, 20, 80, 1)));
        let at = listen_at(Reach::Nat, gw).unwrap();
        assert_eq!(at.bind, "172.20.80.1".parse::<IpAddr>().unwrap());
        assert_eq!(at.dial, "172.20.80.1");
        let at = listen_at(Reach::HostLoopback, None).unwrap();
        assert_eq!(at.bind, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(at.dial, "192.168.127.254");
        // No route, or a route that would mean every interface: refused,
        // never widened to 0.0.0.0.
        assert!(listen_at(Reach::Nat, None).is_err());
        assert!(listen_at(Reach::Nat, Some(Ipv4Addr::UNSPECIFIED)).is_err());
        assert!(listen_at(Reach::Nat, default_gateway("10.0.0.0/8 dev eth0")).is_err());
        assert!(linux_listen_at(Some(IpAddr::V4(Ipv4Addr::UNSPECIFIED))).is_err());
        assert!(linux_listen_at(None).is_err());
        // Negative control: a real address is taken as it is.
        let at = linux_listen_at(Some("192.168.4.49".parse().unwrap())).unwrap();
        assert_eq!(at.bind, "192.168.4.49".parse::<IpAddr>().unwrap());
        assert_eq!(at.dial, LINUX_HOST_ALIAS);
    }
}
