//! The values camera-box relies on (intercom#55): the unit's, and the package's members.

use std::path::Path;
use std::process::Command;

fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/.."))
}

#[test]
fn the_unit_has_the_agreed_values() {
    let unit = std::fs::read_to_string(root().join("systemd/intercom-cambox.service")).unwrap();
    let lines: Vec<&str> = unit.lines().collect();
    for line in [
        "ExecStart=/usr/local/bin/intercom-cambox --config /etc/intercom-cambox/config.toml",
        "Restart=on-failure",
        "RestartSec=2",
        "StartLimitIntervalSec=0",
        "TimeoutStopSec=5",
        "Nice=10",
        // The audio thread's SCHED_FIFO grant (intercom#55), exactly its priority.
        "LimitRTPRIO=10",
        "DynamicUser=yes",
        "SupplementaryGroups=audio input",
        "CapabilityBoundingSet=",
    ] {
        assert!(lines.contains(&line), "{line}");
    }
    assert_eq!(intercom_cambox::audio_sched::AUDIO_RT_PRIORITY, 10);
    let exit = intercom_cambox::service::EXIT_CONFIG;
    assert_eq!(exit, 78);
    let prevent = format!("RestartPreventExitStatus={exit}");
    assert!(lines.contains(&prevent.as_str()));
    // camera-box sets the CPU set in a drop-in.
    assert!(!lines.iter().any(|l| l.starts_with("CPUAffinity=")));
}

#[test]
fn the_package_has_exactly_its_members_and_the_same_bytes_each_time() {
    let dir = tempfile::tempdir().unwrap();
    let package = |name: &str| {
        let out = dir.path().join(name);
        let status = Command::new(root().join("scripts/package_cambox.sh"))
            .arg(env!("CARGO_BIN_EXE_intercom-cambox"))
            .arg(&out)
            .status();
        assert!(status.unwrap().success());
        out
    };
    let (first, second) = (package("first"), package("second"));
    let name = "intercom-cambox-linux-amd64.tar.gz";
    let bytes = |dir: &Path| std::fs::read(dir.join(name)).unwrap();
    assert_eq!(bytes(&first), bytes(&second));

    let run = |program: &str, args: &[&str]| {
        let output = Command::new(program)
            .args(args)
            .current_dir(&first)
            .output();
        let output = output.unwrap();
        assert!(output.status.success(), "{program}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    run("sha256sum", &["-c", &format!("{name}.sha256")]);
    let listing = run("tar", &["-tvzf", name]);
    let members: Vec<(&str, &str)> = listing
        .lines()
        .map(|l| (&l[..10], l.rsplit(' ').next().unwrap()))
        .collect();
    let expected = [
        ("-rw-r--r--", "README.md"),
        ("-rw-r--r--", "button-vectors.json"),
        ("-rwxr-xr-x", "intercom-cambox"),
        ("-rw-r--r--", "intercom-cambox.example.toml"),
        ("-rw-r--r--", "intercom-cambox.service"),
        ("-rw-r--r--", "status-sample.json"),
    ];
    assert_eq!(members, expected);
}

/// The shipped README must keep naming the risk that the gate leaves.
#[test]
fn the_readme_says_that_the_gate_is_not_authentication() {
    let readme = std::fs::read_to_string(root().join("cambox/README.md")).unwrap();
    for text in [
        "This is not authentication",
        "RECEIVES THE\n  MIC AUDIO",
        "for up to 2 seconds",
        "VBAN is not encrypted",
    ] {
        assert!(readme.contains(text), "{text}");
    }
}
