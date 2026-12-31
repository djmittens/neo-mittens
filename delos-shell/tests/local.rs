use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn gateway_discovery_requires_a_host() {
    let dir = std::env::temp_dir().join(format!("board-local-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::create_dir(dir.join("neo-mittens")).unwrap();
    let stub = dir.join("tailscale");
    fs::write(&stub, "#!/bin/sh\necho '{}'\n").unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
    let mut board = Command::new(env!("CARGO_BIN_EXE_delos-board"));
    board.env_clear().env("PATH", &dir).env("XDG_CONFIG_HOME", &dir).arg("sources");
    assert!(board.output().unwrap().status.success());
    fs::write(dir.join("neo-mittens/local.env"), include_str!("../../local.env.example")).unwrap();
    let result = board.output().unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("Tailscale is not connected"));
    assert!(board.env("OBELISK_HOST", "").output().unwrap().status.success());
    fs::remove_dir_all(dir).unwrap();
}
