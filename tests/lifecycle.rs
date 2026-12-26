//! Integration tests for CLI config, skill, pi-extension, REPL cancellation,
//! and lifecycle observe/apply/uninstall safety.

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output},
};

const BIN: &str = env!("CARGO_BIN_EXE_nui-neon");

struct Sandbox {
    dir: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("nui-neon-lc-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self {
            dir: dir.canonicalize().unwrap(),
        }
    }

    fn cmd(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .args(args)
            .env_remove("NUI_NEON_STATE")
            .env_remove("NUI_NEON_CONFIG")
            .env_remove("NUI_NEON_PANE")
            .env("HOME", &self.dir)
            .env("XDG_CONFIG_HOME", self.dir.join("xdg-config"))
            .env("XDG_STATE_HOME", self.dir.join("xdg-state"))
            .env("XDG_CACHE_HOME", self.dir.join("xdg-cache"))
            .env("XDG_RUNTIME_DIR", self.dir.join("xdg-runtime"))
            .env("CARGO_INSTALL_ROOT", self.dir.join("cargo-root"))
            .output()
            .unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn config_skill_and_pi_extension_work_without_starting_server() {
    let sb = Sandbox::new("config");
    let cfg = sb.dir.join("my-config");
    let state = sb.dir.join("my-state.kdl");

    let path_out = sb.cmd(&[
        "--state",
        state.to_str().unwrap(),
        "--config",
        cfg.to_str().unwrap(),
        "config",
        "path",
    ]);
    assert!(path_out.status.success());
    assert!(
        String::from_utf8_lossy(&path_out.stdout)
            .trim()
            .ends_with("my-config/decoration.kdl")
    );

    // Observe init does not write file.
    let init_obs = sb.cmd(&["--config", cfg.to_str().unwrap(), "config", "init"]);
    assert!(init_obs.status.success());
    assert!(!cfg.join("decoration.kdl").exists());

    // Apply init creates file and refuses to overwrite.
    let init_app = sb.cmd(&[
        "--config",
        cfg.to_str().unwrap(),
        "config",
        "init",
        "--apply",
    ]);
    assert!(init_app.status.success());
    assert!(cfg.join("decoration.kdl").is_file());
    let init_again = sb.cmd(&[
        "--config",
        cfg.to_str().unwrap(),
        "config",
        "init",
        "--apply",
    ]);
    assert!(!init_again.status.success());

    // Validate starter config with `config check` and profile init.
    assert!(
        sb.cmd(&["--config", cfg.to_str().unwrap(), "config", "check"])
            .status
            .success()
    );
    assert!(
        sb.cmd(&[
            "--config",
            cfg.to_str().unwrap(),
            "--profile",
            "work",
            "config",
            "init",
            "--apply"
        ])
        .status
        .success()
    );
    assert!(cfg.join("profiles/work.kdl").is_file());

    // Skill & pi-extension print verbatim without creating state.
    let skill = sb.cmd(&["skill"]);
    assert!(skill.status.success());
    assert!(String::from_utf8_lossy(&skill.stdout).contains("# nui-neon"));

    let ext = sb.cmd(&["pi-extension"]);
    assert!(ext.status.success());
    assert!(String::from_utf8_lossy(&ext.stdout).contains("agent_settled"));
    assert!(!state.exists());
}

#[test]
fn uninstall_observes_by_default_protects_home_and_does_not_follow_symlinks() {
    let sb = Sandbox::new("uninstall");
    let cargo_bin = sb.dir.join("cargo-root/bin");
    fs::create_dir_all(&cargo_bin).unwrap();
    let managed = cargo_bin.join("nui-neon");
    fs::write(&managed, "#!/bin/sh\necho 'nui-neon 0.1.0'\n").unwrap();
    fs::set_permissions(&managed, fs::Permissions::from_mode(0o700)).unwrap();

    // Create symlink at XDG config dir pointing to a sensitive external target.
    let real_target = sb.dir.join("keep-me");
    fs::create_dir_all(&real_target).unwrap();
    fs::write(real_target.join("important.txt"), "do not delete").unwrap();
    let xdg_cfg = sb.dir.join("xdg-config");
    fs::create_dir_all(&xdg_cfg).unwrap();
    symlink(&real_target, xdg_cfg.join("nui-neon")).unwrap();

    let state_file = sb.dir.join("xdg-state/nui-neon/state.kdl");
    fs::create_dir_all(state_file.parent().unwrap()).unwrap();
    fs::write(&state_file, "state version=1 {}\n").unwrap();

    // Observe only: nothing deleted.
    let obs = sb.cmd(&["uninstall"]);
    assert!(obs.status.success());
    assert!(managed.exists());
    assert!(state_file.exists());

    // Refuse protected directory (HOME itself as --config).
    let refused = sb.cmd(&["--config", sb.dir.to_str().unwrap(), "uninstall", "--apply"]);
    assert!(!refused.status.success());
    assert!(managed.exists());

    // Apply uninstall: removes binary, state, and symlink — NEVER the symlink target!
    let app = sb.cmd(&["uninstall", "--apply"]);
    assert!(
        app.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&app.stderr)
    );
    assert!(!managed.exists());
    assert!(!state_file.exists());
    assert!(fs::symlink_metadata(xdg_cfg.join("nui-neon")).is_err());
    assert!(
        Path::new(&real_target.join("important.txt")).is_file(),
        "symlink target must remain intact"
    );
}
