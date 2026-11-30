//! The real power button devices: every `/dev/input/event0` to `event9` that reports KEY_POWER, the
//! same set camera-box's reader uses. Opened read-only, non-blocking and never grabbed, so each
//! program gets every press. Each device must time its events with CLOCK_MONOTONIC.

use std::fs::OpenOptions;
use std::io::{Error, ErrorKind};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use crate::button::{EV_KEY, KEY_POWER};
use crate::button_reader::{ButtonDevice, ButtonSource};

/// `/dev/input/event0` up to, not including, this one.
const DEVICES: u32 = 10;

/// The key bitmap read from a device: enough for KEY_POWER (116).
const KEY_BYTES: usize = 96;

/// `EVIOCGBIT(EV_KEY, KEY_BYTES)`, from linux/input.h.
const EVIOCGBIT_KEY: libc::c_ulong = (2 << 30)
    | ((KEY_BYTES as libc::c_ulong) << 16)
    | (0x45 << 8)
    | (0x20 + EV_KEY as libc::c_ulong);
/// `EVIOCSCLOCKID`, from linux/input.h.
const EVIOCSCLOCKID: libc::c_ulong = (1 << 30) | (4 << 16) | (0x45 << 8) | 0xa0;

pub struct Evdev {
    dir: PathBuf,
}

impl Default for Evdev {
    fn default() -> Self {
        Evdev {
            dir: PathBuf::from("/dev/input"),
        }
    }
}

fn has_power_key(fd: RawFd) -> std::io::Result<bool> {
    let mut keys = [0u8; KEY_BYTES];
    // SAFETY: `fd` is open and the kernel writes at most KEY_BYTES bytes into `keys`.
    if unsafe { libc::ioctl(fd, EVIOCGBIT_KEY, keys.as_mut_ptr()) } < 0 {
        return Err(Error::last_os_error());
    }
    Ok(keys[usize::from(KEY_POWER / 8)] & (1 << (KEY_POWER % 8)) != 0)
}

fn use_monotonic_clock(fd: RawFd) -> std::io::Result<()> {
    let clock: libc::c_int = libc::CLOCK_MONOTONIC;
    // SAFETY: `fd` is open and the kernel reads one int from `clock`.
    if unsafe { libc::ioctl(fd, EVIOCSCLOCKID, &clock) } < 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

impl Evdev {
    fn open(&self, number: u32) -> Result<Option<ButtonDevice>, String> {
        let name = format!("event{number}");
        let opened = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(self.dir.join(&name));
        let file = match opened {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound || e.raw_os_error() == Some(libc::ENODEV) => {
                return Ok(None)
            }
            // It could be the button, so its presses could be missed.
            Err(e) => return Err(format!("{name} cannot be opened: {e}")),
        };
        match has_power_key(file.as_raw_fd()) {
            Ok(true) => {}
            Ok(false) => return Ok(None),
            Err(e) => return Err(format!("{name} does not tell its keys: {e}")),
        }
        use_monotonic_clock(file.as_raw_fd())
            .map_err(|e| format!("{name} cannot use CLOCK_MONOTONIC: {e}"))?;
        Ok(Some(ButtonDevice { number, file }))
    }
}

impl ButtonSource for Evdev {
    fn open_all(&self) -> Result<Vec<ButtonDevice>, String> {
        let mut devices = Vec::new();
        for number in 0..DEVICES {
            devices.extend(self.open(number)?);
        }
        if devices.is_empty() {
            return Err("no input device reports KEY_POWER".to_string());
        }
        Ok(devices)
    }

    fn present(&self) -> Vec<u32> {
        (0..DEVICES)
            .filter(|n| self.dir.join(format!("event{n}")).exists())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_numbers_are_those_of_linux_input_h() {
        assert_eq!(EVIOCGBIT_KEY, 0x8060_4521);
        assert_eq!(EVIOCSCLOCKID, 0x4004_45a0);
    }

    #[test]
    fn no_devices_and_unusable_devices_are_errors_with_a_reason() {
        let dir = tempfile::tempdir().unwrap();
        let source = Evdev {
            dir: dir.path().to_path_buf(),
        };
        assert!(source.present().is_empty());
        let error = source.open_all().err().unwrap();
        assert_eq!(error, "no input device reports KEY_POWER");
        // Not an input device at all; event10 is out of range.
        std::fs::write(dir.path().join("event3"), b"").unwrap();
        std::fs::write(dir.path().join("event10"), b"").unwrap();
        assert_eq!(source.present(), [3]);
        let error = source.open_all().err().unwrap();
        assert!(
            error.starts_with("event3 does not tell its keys"),
            "{error}"
        );
    }
}
