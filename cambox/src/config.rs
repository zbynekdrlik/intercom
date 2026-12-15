//! The service's one config file: TOML, written by camera-box's setup. This crate owns the schema.
//! An unknown key, a missing required key or a bad value is an error with a reason, found before
//! the card or UDP 6980 is touched.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Deserialize;

use crate::lead::{LEAD_MARGIN_FRAMES, LEAD_MARGIN_MAX_FRAMES, LEAD_MARGIN_MIN_FRAMES};

/// The longest stream name the VBAN codec keeps (16 bytes with the closing NUL).
pub const MAX_STREAM_NAME: usize = intercom_vban::VBAN_STREAM_NAME_SIZE - 1;

/// Places a `state_file` may not be in: not kept across the service's restarts.
/// `/run` (and its `/var/run` link) is a tmpfs: an off stored there is lost at the next reboot.
pub const TEMPORARY_PLACES: [&str; 6] =
    ["/tmp", "/var/tmp", "/dev/shm", "/run", "/var/run", "/proc"];

/// Where one configured hub is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubTarget {
    /// An IPv4 literal: never looked up.
    Literal(Ipv4Addr),
    /// A name, looked up again and again while the service runs.
    Name(String),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The VBAN stream name, both ways (`camN`).
    pub stream_name: String,
    /// The one hub: an IPv4 literal or a name. The mic goes to it and to nobody else.
    pub hub: String,
    /// Where the read-only status page listens. Required, and never every interface.
    pub status_bind: SocketAddr,
    /// The ALSA id of the headset card (`hw:CARD=<card>,DEV=0`).
    #[serde(default = "default_card")]
    pub card: String,
    /// Whether this box has a power button. Without one the mic stays muted for good.
    #[serde(default = "default_true")]
    pub button: bool,
    #[serde(default = "default_sidetone_gain")]
    pub sidetone_gain: f32,
    #[serde(default = "default_mic_gain")]
    pub mic_gain: f32,
    #[serde(default = "default_headphone_gain")]
    pub headphone_gain: f32,
    #[serde(default = "default_true")]
    pub limiter_enabled: bool,
    /// The limiter's threshold as a share of full scale (0.5 = -6 dB).
    #[serde(default = "default_limiter_threshold")]
    pub limiter_threshold: f32,
    /// The playback lead held before each write, in frames at 48 kHz (intercom#55): what covers
    /// the audio thread waking late. The sidetone is about this plus 205 frames (4.3 ms: one
    /// 128-frame write, the 1 ms capture packet and the resampler's look-ahead).
    #[serde(default = "default_playback_lead_frames")]
    pub playback_lead_frames: i64,
    /// The machine's rig name for dcontroller's rig-service contract v2 (intercom#86, §2), used
    /// when mediabox wrote no `/etc/mediabox/machine.json`. Never derived from the hostname.
    #[serde(default)]
    pub machine_name: Option<String>,
    /// Where the service's on/off survives a restart and a reboot (intercom#86, §3): a writable
    /// path camera-box/mediabox chooses (the camera's root is read-only). Absent = the service is
    /// not switchable (`switchable: false`, `PUT /api/state` refused).
    #[serde(default)]
    pub state_file: Option<PathBuf>,
    /// Besides the box itself (loopback), the addresses allowed to `PUT /api/state`.
    #[serde(default)]
    pub controllers: Vec<IpAddr>,
}

fn default_card() -> String {
    "HID".to_string()
}
fn default_true() -> bool {
    true
}
fn default_sidetone_gain() -> f32 {
    100.0
}
fn default_mic_gain() -> f32 {
    12.0
}
fn default_headphone_gain() -> f32 {
    15.0
}
fn default_limiter_threshold() -> f32 {
    0.5
}
fn default_playback_lead_frames() -> i64 {
    LEAD_MARGIN_FRAMES
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("{} is not valid", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let config: Config = toml::from_str(text)?;
        config.check()?;
        Ok(config)
    }

    /// The state file when the service can write it (intercom#86): its directory exists and is
    /// writable for this process. `None` = not switchable (no `state_file`, or a read-only place:
    /// the camera's root is read-only and the unit runs `ProtectSystem=strict`).
    pub fn writable_state_file(&self) -> Option<&Path> {
        let file = self.state_file.as_deref()?;
        let dir = file.parent()?;
        let c = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).ok()?;
        // SAFETY: access only reads the NUL-terminated path.
        (unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) } == 0).then_some(file)
    }

    /// What `hub` is. Only call it on a checked config.
    pub fn hub_target(&self) -> Result<HubTarget> {
        parse_hub(&self.hub)
    }

    fn check(&self) -> Result<()> {
        let name = &self.stream_name;
        if name.is_empty()
            || name.len() > MAX_STREAM_NAME
            || !name.bytes().all(|b| b.is_ascii_graphic())
        {
            bail!("stream_name {name:?} must be 1 to {MAX_STREAM_NAME} printable ASCII characters without spaces");
        }
        self.hub_target()?;
        if self.status_bind.ip().is_unspecified()
            || self.status_bind.ip().to_canonical().is_unspecified()
        {
            bail!(
                "status_bind {} listens on every interface: name one address",
                self.status_bind
            );
        }
        if self.status_bind.port() == 0 {
            bail!("status_bind {} has no port", self.status_bind);
        }
        // The id also names /proc/asound/<card>, which is a link only for a card's id.
        let id_ok = self.card.len() <= 15
            && self.card.starts_with(|c: char| c.is_ascii_alphabetic())
            && self
                .card
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !id_ok {
            bail!(
                "card {:?} is not an ALSA card id (as in /proc/asound/cards, for example HID)",
                self.card
            );
        }
        for (key, value) in [
            ("sidetone_gain", self.sidetone_gain),
            ("mic_gain", self.mic_gain),
            ("headphone_gain", self.headphone_gain),
        ] {
            if !(0.0..=1000.0).contains(&value) {
                bail!("{key} {value} is not between 0 and 1000");
            }
        }
        if !(0.01..=1.0).contains(&self.limiter_threshold) {
            bail!(
                "limiter_threshold {} is not between 0.01 and 1",
                self.limiter_threshold
            );
        }
        if let Some(name) = &self.machine_name {
            if name.trim().is_empty() || name.trim() != name {
                bail!("machine_name {name:?} must be a rig name without surrounding spaces");
            }
        }
        if let Some(file) = &self.state_file {
            if !file.is_absolute() {
                bail!("state_file {} must be an absolute path", file.display());
            }
            if file
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                bail!("state_file {} must not contain ..", file.display());
            }
            // The unit's DynamicUser gives the service a private /tmp and removes its IPC files at
            // every stop, and /run is a tmpfs: an off stored there would not survive a restart or
            // a reboot. Fatal on purpose, like any other config error (exit 78): provisioning
            // must name a persistent place.
            if let Some(place) = TEMPORARY_PLACES.iter().find(|p| file.starts_with(p)) {
                bail!(
                    "state_file {} is under {place}, which does not survive a restart: name a persistent directory",
                    file.display()
                );
            }
        }
        if let Some(ip) = self.controllers.iter().find(|ip| ip.is_unspecified()) {
            bail!("controllers: {ip} is not the address of one host");
        }
        let lead = LEAD_MARGIN_MIN_FRAMES..=LEAD_MARGIN_MAX_FRAMES;
        if !lead.contains(&self.playback_lead_frames) {
            bail!(
                "playback_lead_frames {} is not between {} and {}",
                self.playback_lead_frames,
                lead.start(),
                lead.end()
            );
        }
        Ok(())
    }
}

/// Whether a hub can be at this address at all (a DNS filter may answer 0.0.0.0).
pub fn usable_hub_address(ip: Ipv4Addr) -> bool {
    !(ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast())
}

fn parse_hub(text: &str) -> Result<HubTarget> {
    if let Ok(ip) = text.parse::<Ipv4Addr>() {
        if !usable_hub_address(ip) {
            bail!("hub {text:?} is not the address of one host");
        }
        return Ok(HubTarget::Literal(ip));
    }
    let name = text.strip_suffix('.').unwrap_or(text).to_ascii_lowercase();
    let label_ok = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    // A name of digits and dots only is a mistyped address, never a host name.
    let only_digits = name.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    if name.len() > 253 || only_digits || !name.split('.').all(label_ok) {
        bail!("hub {text:?} is neither an IPv4 address nor a host name (no port, no IPv6)");
    }
    Ok(HubTarget::Name(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str =
        "stream_name = \"cam7\"\nhub = \"Strih-SNV.lan.\"\nstatus_bind = \"127.0.0.1:8793\"\n";

    fn with(line: &str) -> String {
        // Replace the key when GOOD has it, else append it.
        let key = line.split('=').next().unwrap().trim();
        let mut out: Vec<String> = GOOD
            .lines()
            .filter(|l| l.split('=').next().unwrap().trim() != key)
            .map(str::to_string)
            .collect();
        out.push(line.to_string());
        out.join("\n")
    }

    fn refusal(text: &str) -> String {
        format!("{:#}", Config::parse(text).expect_err(text))
    }

    #[test]
    fn the_defaults_are_the_in_program_intercoms() {
        let c = Config::parse(GOOD).unwrap();
        assert_eq!((c.card.as_str(), c.button), ("HID", true));
        assert_eq!(
            (c.sidetone_gain, c.mic_gain, c.headphone_gain),
            (100.0, 12.0, 15.0)
        );
        assert_eq!((c.limiter_enabled, c.limiter_threshold), (true, 0.5));
        assert_eq!(c.playback_lead_frames, 256);
        assert_eq!(
            c.hub_target().unwrap(),
            HubTarget::Name("strih-snv.lan".into())
        );
    }

    #[test]
    fn the_shipped_example_is_valid() {
        Config::parse(include_str!("../intercom-cambox.example.toml")).unwrap();
    }

    #[test]
    fn the_hub_is_checked() {
        let literal = Config::parse(&with("hub = \"10.77.9.202\"")).unwrap();
        let ip = Ipv4Addr::new(10, 77, 9, 202);
        assert_eq!(literal.hub_target().unwrap(), HubTarget::Literal(ip));
        let without = "stream_name = \"cam7\"\nstatus_bind = \"127.0.0.1:1\"\n";
        assert!(refusal(without).contains("hub"));
        for (line, reason) in [
            ("hub = \"0.0.0.0\"", "one host"),
            ("hub = \"224.0.0.1\"", "one host"),
            ("hub = \"255.255.255.255\"", "one host"),
            ("hub = \"10.77.9\"", "neither"),
            ("hub = \"10.77.9.999\"", "neither"),
            ("hub = \"strih.lan:6980\"", "neither"),
            ("hub = \"::1\"", "neither"),
            ("hub = \"\"", "neither"),
            ("hub = \"-a\"", "neither"),
            ("hub = [\"a\", \"b\"]", "invalid type"),
        ] {
            let error = refusal(&with(line));
            assert!(error.contains(reason), "{line}: {error}");
        }
    }

    #[test]
    fn the_status_address_is_required_and_is_one_address() {
        let without = "stream_name = \"cam7\"\nhub = \"a\"\n";
        assert!(refusal(without).contains("status_bind"));
        for line in [
            "status_bind = \"0.0.0.0:8793\"",
            "status_bind = \"[::]:8793\"",
            "status_bind = \"[::ffff:0.0.0.0]:8793\"",
        ] {
            assert!(refusal(&with(line)).contains("every interface"), "{line}");
        }
        assert!(refusal(&with("status_bind = \"127.0.0.1:0\"")).contains("no port"));
    }

    #[test]
    fn every_other_bad_value_is_refused_with_its_key() {
        for (line, reason) in [
            ("stream_name = \"\"", "stream_name"),
            ("stream_name = \"sixteen-byte-nam\"", "stream_name"),
            ("stream_name = \"cam 7\"", "stream_name"),
            ("card = \"\"", "card"),
            ("card = \"0\"", "card"),
            ("card = \"HID,DEV=1\"", "card"),
            ("card = \"../x\"", "card"),
            ("mic_gain = -1.0", "mic_gain"),
            ("mic_gain = nan", "mic_gain"),
            ("headphone_gain = inf", "headphone_gain"),
            ("sidetone_gain = 1001.0", "sidetone_gain"),
            ("limiter_threshold = 0.0", "limiter_threshold"),
            ("button = \"yes\"", "button"),
            ("hub_networks = [\"10.77.0.0/16\"]", "unknown field"),
            ("hubs = [\"a\", \"b\"]", "unknown field"),
            ("target = \"strih.lan\"", "unknown field"),
        ] {
            let error = refusal(&with(line));
            assert!(error.contains(reason), "{line}: {error}");
        }
    }

    #[test]
    fn the_playback_lead_is_taken_from_64_to_768_frames() {
        for frames in [64, 128, 256, 768] {
            let c = Config::parse(&with(&format!("playback_lead_frames = {frames}"))).unwrap();
            assert_eq!(c.playback_lead_frames, frames);
        }
        for line in [
            "playback_lead_frames = 63",
            "playback_lead_frames = 769",
            "playback_lead_frames = 1024",
            "playback_lead_frames = 0",
            "playback_lead_frames = -256",
        ] {
            let error = refusal(&with(line));
            assert!(error.contains("between 64 and 768"), "{line}: {error}");
        }
        let error = refusal(&with("playback_lead_frames = 256.0"));
        assert!(error.contains("playback_lead_frames"), "{error}");
    }

    #[test]
    fn a_missing_file_is_an_error_with_its_path() {
        let error = Config::load(Path::new("/nonexistent/cambox.toml")).unwrap_err();
        assert!(format!("{error:#}").contains("/nonexistent/cambox.toml"));
    }
}
