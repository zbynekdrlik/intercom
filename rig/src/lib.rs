//! dcontroller's rig-service contract v2 (`zbynekdrlik/dcontroller` `docs/rig-service-contract.md`,
//! intercom#86): the parts the hub and the cambox service share.
//!
//! - **The machine (§2).** [`machine_identity`] reads `/etc/mediabox/machine.json` when mediabox
//!   wrote one (its name and addresses win), else takes the name from the service's own config and
//!   the addresses live from the OS ([`live_ipv4`] filtered by [`is_rig_address`]). The name is
//!   never derived from the hostname. No name = no `machine` field (an older service, §7).
//! - **On and off (§3).** The state is a small JSON file ([`StateFile`]), written atomically, read
//!   once at start. A service that reads `off` starts only its API. A change is applied by a
//!   restart: the service writes the new state, answers 202, and exits with [`RESTART_EXIT_CODE`];
//!   the unit's `Restart=on-failure` brings it back in the new mode. A restart is the one path that
//!   provably holds no device and no socket afterwards (design: intercom#86 comment 7739851150).
//! - [`ContractFields`] is what both services flatten into their `/api/status`.
//!
//! Std, serde and libc only, and it logs nothing: each service logs with its own subscriber.

use std::io::Write;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

/// The contract version a service speaking this crate reports.
pub const CONTRACT_VERSION: u32 = 2;

/// Places a state file may not be in: private per run (`/tmp`, `/var/tmp` under `PrivateTmp`),
/// removed at a stop (`/dev/shm`, `/run/user`) or a tmpfs lost at reboot (`/run` and its
/// `/var/run` + `/var/lock` links), or not a file system at all (`/proc`).
pub const TEMPORARY_PLACES: [&str; 7] = [
    "/tmp",
    "/var/tmp",
    "/dev/shm",
    "/run",
    "/var/run",
    "/var/lock",
    "/proc",
];

/// The state file's path rule for both services: absolute, no `..`, never in a
/// [`TEMPORARY_PLACES`] (whole components: `/tmpfoo` is fine). The error is the config error's text.
pub fn check_state_path(file: &std::path::Path) -> Result<(), String> {
    if !file.is_absolute() {
        return Err(format!(
            "state_file {} must be an absolute path",
            file.display()
        ));
    }
    if file
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!("state_file {} must not contain ..", file.display()));
    }
    if let Some(place) = TEMPORARY_PLACES.iter().find(|p| file.starts_with(p)) {
        return Err(format!(
            "state_file {} is under {place}, which does not survive a restart or a reboot: name a persistent directory",
            file.display()
        ));
    }
    Ok(())
}

/// Whether this process may create and rename files in `file`'s directory (`access(W_OK|X_OK)`,
/// so a unit's `ReadWritePaths` / `ProtectSystem` and the dynamic uid all count): `switchable`.
pub fn state_dir_writable(file: &std::path::Path) -> bool {
    let Some(dir) = file.parent() else {
        return false;
    };
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    // SAFETY: access only reads the NUL-terminated path.
    unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

/// mediabox's machine identity file (camera-box#1602): `{name, venue, addresses}`, written by root.
pub const MEDIABOX_MACHINE_FILE: &str = "/etc/mediabox/machine.json";

/// The exit code that asks systemd for a restart into the new state (`EX_TEMPFAIL`). Both units run
/// with `Restart=on-failure`, and the cambox's `RestartPreventExitStatus=78` leaves 75 restarting.
pub const RESTART_EXIT_CODE: i32 = 75;

/// A service's function, not its process (§3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceState {
    On,
    Off,
}

impl ServiceState {
    pub fn as_str(self) -> &'static str {
        match self {
            ServiceState::On => "on",
            ServiceState::Off => "off",
        }
    }
}

/// The machine a service runs on (§2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Machine {
    /// The rig name (`strih-pp`, `cam2`, `mediabox-besiedka-snv`), never the OS hostname.
    pub name: String,
    /// Every IPv4 address on the rig's networks: the control LAN and the Dante network.
    pub addresses: Vec<String>,
}

/// The contract fields a service adds to its `/api/status` (`#[serde(flatten)]`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ContractFields {
    pub contract: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<Machine>,
    pub state: ServiceState,
    pub switchable: bool,
}

impl ContractFields {
    pub fn new(machine: Option<Machine>, state: ServiceState, switchable: bool) -> Self {
        ContractFields {
            contract: CONTRACT_VERSION,
            machine,
            state,
            switchable,
        }
    }
}

/// Where the machine identity came from, for the service's own log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachineSource {
    /// `/etc/mediabox/machine.json`.
    Mediabox,
    /// The service's own config, with the addresses read live.
    Config,
    /// Neither: the status carries no `machine`.
    None,
}

/// The result of [`machine_identity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineIdentity {
    pub machine: Option<Machine>,
    pub source: MachineSource,
    /// The mediabox file exists but could not be used (then the config name is used, if any).
    pub mediabox_error: Option<String>,
}

#[derive(Deserialize)]
struct MachineJson {
    name: String,
    #[serde(default)]
    addresses: Vec<String>,
}

/// Read mediabox's file. A missing file is `Ok(None)`; an unreadable or malformed one, or one with
/// an empty name, is an error.
pub fn read_mediabox_machine(path: &Path) -> Result<Option<Machine>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let parsed: MachineJson =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let name = parsed.name.trim();
    if name.is_empty() {
        return Err(format!("{}: empty name", path.display()));
    }
    Ok(Some(Machine {
        name: name.to_string(),
        addresses: parsed.addresses,
    }))
}

/// The machine identity (§2): mediabox's file first, else the config's name with the live addresses.
/// `live` is called only when the config's name is used.
pub fn machine_identity(
    mediabox_file: &Path,
    config_name: Option<&str>,
    live: impl FnOnce() -> Vec<Ipv4Addr>,
) -> MachineIdentity {
    let mediabox_error = match read_mediabox_machine(mediabox_file) {
        Ok(Some(machine)) => {
            return MachineIdentity {
                machine: Some(machine),
                source: MachineSource::Mediabox,
                mediabox_error: None,
            }
        }
        Ok(None) => None,
        Err(e) => Some(e),
    };
    let name = config_name.map(str::trim).filter(|n| !n.is_empty());
    match name {
        Some(name) => MachineIdentity {
            machine: Some(Machine {
                name: name.to_string(),
                addresses: rig_addresses(live()),
            }),
            source: MachineSource::Config,
            mediabox_error,
        },
        None => MachineIdentity {
            machine: None,
            source: MachineSource::None,
            mediabox_error,
        },
    }
}

/// An address on a rig network: not unspecified, loopback, link-local (169.254/16), broadcast or the
/// tailnet's CGNAT range (100.64/10, a remote-access overlay, not a rig network).
pub fn is_rig_address(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    let cgnat = o[0] == 100 && (o[1] & 0xC0) == 64;
    !(ip.is_unspecified() || ip.is_loopback() || ip.is_link_local() || ip.is_broadcast() || cgnat)
}

/// The rig addresses among `all`, in their order, each once.
pub fn rig_addresses(all: Vec<Ipv4Addr>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for ip in all.into_iter().filter(|ip| is_rig_address(*ip)) {
        let s = ip.to_string();
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// Interface name prefixes that are never the machine's way in on the rig: container and VM
/// bridges, VPNs (a docker0 172.17.0.1 or a virbr0 192.168.122.1 is no address to reach it by).
/// The hub's WebRTC host candidates use the same list.
pub const VIRTUAL_IFACE_PREFIXES: &[&str] = &[
    "lo",
    "docker",
    "br-",
    "veth",
    "virbr",
    "vnet",
    "tailscale",
    "ts",
    "tun",
    "tap",
    "wg",
    "zt",
    "cni",
    "flannel",
    "lxc",
    "lxd",
    "podman",
];

/// Whether `iface` is a container / VM / VPN interface ([`VIRTUAL_IFACE_PREFIXES`]).
pub fn is_virtual_interface(iface: &str) -> bool {
    VIRTUAL_IFACE_PREFIXES.iter().any(|p| iface.starts_with(p))
}

/// Every IPv4 address of the machine's real interfaces now (`getifaddrs`, minus
/// [`is_virtual_interface`]). An error gives an empty list.
pub fn live_ipv4() -> Vec<Ipv4Addr> {
    real_interface_ipv4(interface_ipv4())
}

/// The addresses of `all` (interface name, IPv4 address) whose interface is not a
/// [`is_virtual_interface`] one, in their order.
pub fn real_interface_ipv4(all: Vec<(String, Ipv4Addr)>) -> Vec<Ipv4Addr> {
    all.into_iter()
        .filter(|(name, _)| !is_virtual_interface(name))
        .map(|(_, ip)| ip)
        .collect()
}

/// Every IPv4 address with its interface's name (`getifaddrs`). An error gives an empty list.
fn interface_ipv4() -> Vec<(String, Ipv4Addr)> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `head` with a list we free below with freeifaddrs; every node is read
    // only while the list lives, `ifa_name` (NUL-terminated) is checked for null, and `ifa_addr`
    // for null and its family before the cast.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut node = head;
        while !node.is_null() {
            let addr = (*node).ifa_addr;
            let name = (*node).ifa_name;
            if !name.is_null() && !addr.is_null() && i32::from((*addr).sa_family) == libc::AF_INET {
                let sin = addr as *const libc::sockaddr_in;
                out.push((
                    std::ffi::CStr::from_ptr(name)
                        .to_string_lossy()
                        .into_owned(),
                    Ipv4Addr::from(u32::from_be((*sin).sin_addr.s_addr)),
                ));
            }
            node = (*node).ifa_next;
        }
        libc::freeifaddrs(head);
    }
    out
}

#[derive(Serialize, Deserialize)]
struct StateJson {
    state: ServiceState,
}

/// The persisted on/off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateFile {
    path: PathBuf,
}

impl StateFile {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        StateFile { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The stored state. A missing file is `on` (a service never switched). An unreadable or
    /// malformed file is an error; the caller decides and logs.
    pub fn load(&self) -> Result<ServiceState, String> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => serde_json::from_str::<StateJson>(&text)
                .map(|s| s.state)
                .map_err(|e| format!("{}: {e}", self.path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ServiceState::On),
            Err(e) => Err(format!("{}: {e}", self.path.display())),
        }
    }

    /// Store `state`: a temporary file beside it, synced, then renamed over it, so a crash leaves
    /// the old state or the new one, never half a file.
    ///
    /// `Err` = the new state is NOT in place. `Ok(Some(warning))` = it is (the rename committed),
    /// only syncing its directory failed, so a power cut right now could still undo it: the caller
    /// logs the warning and goes on, since the state the next start reads is the new one.
    pub fn save(&self, state: ServiceState) -> Result<Option<String>, String> {
        let tmp = self.path.with_extension("tmp");
        let body = serde_json::to_string(&StateJson { state }).map_err(|e| e.to_string())?;
        let write = || -> std::io::Result<()> {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(body.as_bytes())?;
            f.write_all(b"\n")?;
            f.sync_all()?;
            std::fs::rename(&tmp, &self.path)
        };
        write().map_err(|e| format!("{}: {e}", self.path.display()))?;
        // The rename itself survives a power cut only once its directory is synced.
        let dir = match self.path.parent() {
            Some(d) if !d.as_os_str().is_empty() => d,
            _ => std::path::Path::new("."),
        };
        Ok(std::fs::File::open(dir)
            .and_then(|d| d.sync_all())
            .err()
            .map(|e| {
                format!(
                    "{} written, but its directory was not synced: {e}",
                    self.path.display()
                )
            }))
    }
}

/// The body of `PUT /api/state`: `{"state": "on"|"off"}`. The error is the 400's text.
pub fn parse_state_request(body: &[u8]) -> Result<ServiceState, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Req {
        state: String,
    }
    let req: Req = serde_json::from_slice(body)
        .map_err(|e| format!("body must be {{\"state\": \"on\"|\"off\"}}: {e}"))?;
    match req.state.as_str() {
        "on" => Ok(ServiceState::On),
        "off" => Ok(ServiceState::Off),
        other => Err(format!("state must be \"on\" or \"off\", not {other:?}")),
    }
}

/// One change at a time (§3: 409 while another change runs, nothing queues). A taken gate is never
/// given back after a change that was applied: the process exits into the new state.
#[derive(Debug, Default)]
pub struct ChangeGate(AtomicBool);

impl ChangeGate {
    pub const fn new() -> Self {
        ChangeGate(AtomicBool::new(false))
    }

    /// True when this caller now holds the gate.
    pub fn try_begin(&self) -> bool {
        self.0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Give the gate back (a change that was refused or failed).
    pub fn end(&self) {
        self.0.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("intercom-rig-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn rig_address_filter() {
        assert!(is_rig_address(Ipv4Addr::new(10, 77, 8, 202)));
        assert!(is_rig_address(Ipv4Addr::new(10, 77, 7, 115)));
        assert!(is_rig_address(Ipv4Addr::new(192, 168, 1, 5)));
        assert!(is_rig_address(Ipv4Addr::new(100, 63, 255, 255)));
        assert!(is_rig_address(Ipv4Addr::new(100, 128, 0, 1)));
        assert!(!is_rig_address(Ipv4Addr::new(127, 0, 0, 1)));
        assert!(!is_rig_address(Ipv4Addr::new(169, 254, 3, 4)));
        assert!(!is_rig_address(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(!is_rig_address(Ipv4Addr::new(100, 101, 214, 103)));
        assert!(!is_rig_address(Ipv4Addr::new(100, 127, 255, 254)));
        assert!(!is_rig_address(Ipv4Addr::UNSPECIFIED));
        assert!(!is_rig_address(Ipv4Addr::BROADCAST));
    }

    #[test]
    fn container_vm_and_vpn_interfaces_are_not_rig_interfaces() {
        for v in [
            "docker0",
            "br-1a2b",
            "veth9",
            "virbr0",
            "tailscale0",
            "wg0",
            "lo",
        ] {
            assert!(is_virtual_interface(v), "{v}");
        }
        for real in ["eth0", "enp1s0", "wlp2s0", "eno1"] {
            assert!(!is_virtual_interface(real), "{real}");
        }
    }

    /// dev1's interfaces on v1.9.59 (`ip -br -4 addr`): only the two enp38s0 addresses are the
    /// machine's on the rig.
    #[test]
    fn only_real_interfaces_give_addresses() {
        let ip = |a, b, c, d| Ipv4Addr::new(a, b, c, d);
        let all = vec![
            ("lo".to_string(), ip(127, 0, 0, 1)),
            ("enp38s0".to_string(), ip(10, 77, 9, 195)),
            ("enp38s0.70".to_string(), ip(10, 77, 7, 112)),
            ("virbr0".to_string(), ip(192, 168, 122, 1)),
            ("tailscale0".to_string(), ip(100, 104, 8, 125)),
            ("wg0".to_string(), ip(10, 88, 1, 112)),
            ("ztsjslsf7z".to_string(), ip(10, 66, 69, 23)),
            ("br-08ef6f17154e".to_string(), ip(172, 18, 0, 1)),
            ("docker0".to_string(), ip(172, 17, 0, 1)),
        ];
        assert_eq!(
            real_interface_ipv4(all),
            vec![ip(10, 77, 9, 195), ip(10, 77, 7, 112)]
        );
    }

    #[test]
    fn rig_addresses_keep_order_and_drop_duplicates() {
        let all = vec![
            Ipv4Addr::new(127, 0, 0, 1),
            Ipv4Addr::new(10, 77, 8, 202),
            Ipv4Addr::new(100, 104, 8, 125),
            Ipv4Addr::new(10, 77, 7, 115),
            Ipv4Addr::new(10, 77, 8, 202),
        ];
        assert_eq!(rig_addresses(all), vec!["10.77.8.202", "10.77.7.115"]);
    }

    #[test]
    fn mediabox_file_wins_over_the_config_name() {
        let d = tmpdir("mb");
        let f = d.join("machine.json");
        std::fs::write(
            &f,
            r#"{"name":"cam2","venue":"snv","addresses":["10.77.9.62","10.77.7.62"]}"#,
        )
        .unwrap();
        let id = machine_identity(&f, Some("strih-pp"), || panic!("live not read"));
        assert_eq!(id.source, MachineSource::Mediabox);
        assert_eq!(
            id.machine,
            Some(Machine {
                name: "cam2".into(),
                addresses: vec!["10.77.9.62".into(), "10.77.7.62".into()],
            })
        );
        assert_eq!(id.mediabox_error, None);
    }

    #[test]
    fn config_name_takes_live_rig_addresses_without_a_mediabox_file() {
        let d = tmpdir("cfg");
        let id = machine_identity(&d.join("absent.json"), Some(" strih-pp "), || {
            vec![Ipv4Addr::new(127, 0, 0, 1), Ipv4Addr::new(10, 77, 8, 202)]
        });
        assert_eq!(id.source, MachineSource::Config);
        assert_eq!(
            id.machine,
            Some(Machine {
                name: "strih-pp".into(),
                addresses: vec!["10.77.8.202".into()],
            })
        );
    }

    #[test]
    fn a_broken_mediabox_file_is_reported_and_the_config_name_used() {
        let d = tmpdir("broken");
        let f = d.join("machine.json");
        std::fs::write(&f, r#"{"name":"  "}"#).unwrap();
        let id = machine_identity(&f, Some("strih-snv"), Vec::new);
        assert_eq!(id.source, MachineSource::Config);
        assert_eq!(
            id.machine.as_ref().map(|m| m.name.as_str()),
            Some("strih-snv")
        );
        assert!(id.mediabox_error.unwrap().contains("empty name"));

        std::fs::write(&f, "not json").unwrap();
        let id = machine_identity(&f, None, || panic!("live not read"));
        assert_eq!(id.source, MachineSource::None);
        assert_eq!(id.machine, None);
        assert!(id.mediabox_error.is_some());
    }

    #[test]
    fn no_name_anywhere_gives_no_machine() {
        let d = tmpdir("none");
        let id = machine_identity(&d.join("absent.json"), Some("  "), || {
            panic!("live not read")
        });
        assert_eq!(id.machine, None);
        assert_eq!(id.source, MachineSource::None);
        assert_eq!(id.mediabox_error, None);
    }

    #[test]
    fn state_file_round_trip_and_missing_is_on() {
        let d = tmpdir("state");
        let f = StateFile::new(d.join("service-state.json"));
        assert_eq!(f.load(), Ok(ServiceState::On));
        assert_eq!(f.save(ServiceState::Off).unwrap(), None);
        assert_eq!(f.load(), Ok(ServiceState::Off));
        assert_eq!(
            std::fs::read_to_string(f.path()).unwrap(),
            "{\"state\":\"off\"}\n"
        );
        assert!(!d.join("service-state.tmp").exists());
        assert_eq!(f.save(ServiceState::On).unwrap(), None);
        assert_eq!(f.load(), Ok(ServiceState::On));
        std::fs::write(f.path(), "garbage").unwrap();
        assert!(f.load().is_err());
    }

    /// A directory the service may write into but not open (w+x, no r): the rename commits, only
    /// the directory sync fails. That is a warning, never an error: the new state is in place.
    #[test]
    fn a_directory_that_cannot_be_synced_still_saves_with_a_warning() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmpdir("nosync");
        let inner = d.join("wx");
        std::fs::create_dir(&inner).unwrap();
        std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o300)).unwrap();
        let f = StateFile::new(inner.join("s.json"));
        let saved = f.save(ServiceState::Off);
        std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o700)).unwrap();
        let warning = saved
            .unwrap()
            .expect("the directory sync must fail without read permission");
        assert!(warning.contains("not synced"), "{warning}");
        assert_eq!(f.load(), Ok(ServiceState::Off));
    }

    #[test]
    fn the_state_path_rule() {
        use std::path::Path;
        for bad in [
            "rel/s.json",
            "/var/../tmp/s.json",
            "/tmp/s.json",
            "/var/tmp/s.json",
            "/dev/shm/s.json",
            "/run/s.json",
            "/run/user/0/s.json",
            "/var/run/s.json",
            "/var/lock/s.json",
            "/proc/s.json",
        ] {
            assert!(check_state_path(Path::new(bad)).is_err(), "{bad}");
        }
        for good in [
            "/var/lib/intercom-hub/service-state.json",
            "/tmpfoo/s.json",
            "/runner/s.json",
        ] {
            assert_eq!(check_state_path(Path::new(good)), Ok(()), "{good}");
        }
        let d = tmpdir("writable");
        assert!(state_dir_writable(&d.join("s.json")));
        assert!(!state_dir_writable(Path::new("/nonexistent/dir/s.json")));
        assert!(!state_dir_writable(Path::new("/proc/s.json")));
    }

    #[test]
    fn state_file_in_a_missing_directory_fails_to_save() {
        let d = tmpdir("nodir");
        let f = StateFile::new(d.join("missing").join("s.json"));
        assert!(f.save(ServiceState::Off).is_err());
    }

    #[test]
    fn state_requests() {
        assert_eq!(
            parse_state_request(br#"{"state":"on"}"#),
            Ok(ServiceState::On)
        );
        assert_eq!(
            parse_state_request(br#"{"state":"off"}"#),
            Ok(ServiceState::Off)
        );
        assert!(parse_state_request(br#"{"state":"Off"}"#)
            .unwrap_err()
            .contains("\"Off\""));
        assert!(parse_state_request(br#"{"state":"off","x":1}"#).is_err());
        assert!(parse_state_request(b"{}").is_err());
        assert!(parse_state_request(b"off").is_err());
    }

    #[test]
    fn change_gate_admits_one_at_a_time() {
        let g = ChangeGate::new();
        assert!(g.try_begin());
        assert!(!g.try_begin());
        g.end();
        assert!(g.try_begin());
    }

    #[test]
    fn contract_fields_serialise() {
        let f = ContractFields::new(
            Some(Machine {
                name: "strih-pp".into(),
                addresses: vec!["10.77.8.202".into()],
            }),
            ServiceState::Off,
            true,
        );
        assert_eq!(
            serde_json::to_value(&f).unwrap(),
            serde_json::json!({
                "contract": 2,
                "machine": {"name": "strih-pp", "addresses": ["10.77.8.202"]},
                "state": "off",
                "switchable": true
            })
        );
        let none = ContractFields::new(None, ServiceState::On, false);
        assert_eq!(
            serde_json::to_value(&none).unwrap(),
            serde_json::json!({"contract": 2, "state": "on", "switchable": false})
        );
        assert_eq!(ServiceState::On.as_str(), "on");
        assert_eq!(ServiceState::Off.as_str(), "off");
    }

    #[test]
    fn live_ipv4_reads_the_real_interfaces_only() {
        // Every Linux box (and CI runner) has 127.0.0.1 on `lo`, a virtual interface, and at least
        // one real interface with an IPv4 address (dev1: enp38s0, the runner: eth0). A docker0 /
        // virbr0 / tailscale0 address is no way to reach the machine on the rig (dev1 listed
        // 172.17.0.1 and 192.168.122.1 as `machine.addresses` on v1.9.59).
        let live = live_ipv4();
        assert!(!live.contains(&Ipv4Addr::LOCALHOST), "{live:?}");
        assert!(!live.is_empty());
    }
}
