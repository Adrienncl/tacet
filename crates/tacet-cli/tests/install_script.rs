use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!(
            "tacet_install_test_{label}_{}_{ts}_{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

struct Fixture {
    tmp: TempDir,
    repo: PathBuf,
    home: PathBuf,
    prefix: PathBuf,
    target: PathBuf,
    fake_bin: PathBuf,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let tmp = TempDir::new(label);
        let repo = tmp.path().join("repo");
        fs::create_dir_all(repo.join("scripts")).unwrap();
        fs::create_dir_all(repo.join("crates/tacet-cli")).unwrap();
        fs::create_dir_all(repo.join("crates/tacet-daemon")).unwrap();
        fs::write(repo.join("Cargo.toml"), "[workspace]\n").unwrap();
        fs::write(repo.join("crates/tacet-cli/Cargo.toml"), "[package]\n").unwrap();
        fs::write(repo.join("crates/tacet-daemon/Cargo.toml"), "[package]\n").unwrap();
        let script = repo.join("scripts/install.sh");
        fs::copy(repo_root().join("scripts/install.sh"), &script).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let fake_bin = tmp.path().join("fake-bin");
        fs::create_dir_all(&fake_bin).unwrap();
        let fake_cargo = fake_bin.join("cargo");
        fs::write(
            &fake_cargo,
            r#"#!/bin/sh
if [ "${1:-}" = "--version" ]; then
    echo "cargo 0.0-fake"
    exit 0
fi
if [ "${1:-}" = "build" ]; then
    [ -n "${CARGO_TARGET_DIR:-}" ] || exit 1
    mkdir -p "$CARGO_TARGET_DIR/release"
    printf '#!/bin/sh\necho fake tacet\n' > "$CARGO_TARGET_DIR/release/tacet"
    printf '#!/bin/sh\necho fake tacet-daemon\n' > "$CARGO_TARGET_DIR/release/tacet-daemon"
    chmod 0755 "$CARGO_TARGET_DIR/release/tacet" "$CARGO_TARGET_DIR/release/tacet-daemon"
    exit 0
fi
exit 1
"#,
        )
        .unwrap();
        fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755)).unwrap();

        let prefix = home.join(".local/bin");
        Self {
            home,
            prefix,
            target: tmp.path().join("target"),
            repo,
            fake_bin,
            tmp,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with(args, None, None)
    }

    fn run_with(&self, args: &[&str], prefix: Option<&Path>, path: Option<String>) -> Output {
        let path = path.unwrap_or_else(|| {
            format!(
                "{}:{}",
                self.fake_bin.display(),
                env::var("PATH").unwrap_or_default()
            )
        });
        let mut command = Command::new("/bin/sh");
        command
            .arg(self.repo.join("scripts/install.sh"))
            .args(args)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("CARGO_TARGET_DIR", &self.target)
            .env("PATH", path)
            .env_remove("TACET_INSTALL_PREFIX");
        if let Some(prefix) = prefix {
            command.env("TACET_INSTALL_PREFIX", prefix);
        }
        command.output().unwrap()
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn check_and_dry_run_write_nothing_and_missing_cargo_fails() {
    let fixture = Fixture::new("dry");
    for flag in ["--check", "--dry-run", "--help"] {
        let output = fixture.run(&[flag]);
        assert_eq!(output.status.code(), Some(0), "{flag}: {}", stderr(&output));
        assert!(
            !fixture.prefix.exists(),
            "{flag} must not create the prefix"
        );
        assert!(
            !fixture.home.join(".tacet").exists(),
            "{flag} must not create .tacet"
        );
        assert!(
            !fixture.target.exists(),
            "{flag} must not build or create the target directory"
        );
    }
    assert!(stdout(&fixture.run(&["--check"])).contains("check: cargo 0.0-fake"));
    assert!(stdout(&fixture.run(&["--dry-run"])).contains("no files were written"));

    let empty_bin = fixture.tmp.path().join("empty-bin");
    fs::create_dir_all(&empty_bin).unwrap();
    let missing_cargo_path = empty_bin.display().to_string();
    for args in [&["--check"][..], &[][..]] {
        let output = fixture.run_with(args, None, Some(missing_cargo_path.clone()));
        assert_eq!(output.status.code(), Some(1));
        assert!(
            stderr(&output).contains("cargo not found"),
            "{}",
            stderr(&output)
        );
        assert!(!fixture.prefix.exists());
    }
}

#[test]
fn install_copies_binaries_idempotently_and_creates_private_tacet_dir() {
    let fixture = Fixture::new("install");
    let output = fixture.run(&[]);
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert!(stdout(&output).contains("Installed tacet and tacet-daemon"));

    let tacet = fixture.prefix.join("tacet");
    let daemon = fixture.prefix.join("tacet-daemon");
    for binary in [&tacet, &daemon] {
        assert!(binary.is_file(), "missing {}", binary.display());
        assert_eq!(mode(binary), 0o755);
    }
    let first_tacet = fs::read(&tacet).unwrap();
    let first_daemon = fs::read(&daemon).unwrap();
    let run_binary = Command::new(&tacet).output().unwrap();
    assert!(stdout(&run_binary).contains("fake tacet"));

    let data_dir = fixture.home.join(".tacet");
    assert!(data_dir.is_dir());
    assert_eq!(mode(&data_dir), 0o700);
    assert!(!fixture.home.join(".env").exists());
    let staging_entries: Vec<_> = fs::read_dir(&fixture.prefix)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(
        staging_entries.len(),
        2,
        "unexpected files: {staging_entries:?}"
    );

    // A second run overwrites both binaries and stays idempotent without leaving temp files.
    let again = fixture.run(&[]);
    assert_eq!(again.status.code(), Some(0), "stderr: {}", stderr(&again));
    assert_eq!(fs::read(&tacet).unwrap(), first_tacet);
    assert_eq!(fs::read(&daemon).unwrap(), first_daemon);
    assert_eq!(mode(&tacet), 0o755);
    assert_eq!(mode(&daemon), 0o755);
    assert_eq!(mode(&data_dir), 0o700);
    assert_eq!(fs::read_dir(&fixture.prefix).unwrap().count(), 2);

    // TACET_INSTALL_PREFIX overrides the default prefix.
    let custom = fixture.tmp.path().join("custom/bin");
    let custom_output = fixture.run_with(&[], Some(&custom), None);
    assert_eq!(
        custom_output.status.code(),
        Some(0),
        "stderr: {}",
        stderr(&custom_output)
    );
    assert!(custom.join("tacet").is_file());
    assert!(custom.join("tacet-daemon").is_file());
}

#[test]
fn invalid_prefix_or_data_dir_fails_with_clear_error() {
    let fixture = Fixture::new("invalid");
    let prefix_file = fixture.tmp.path().join("not-a-dir");
    fs::write(&prefix_file, "file").unwrap();
    let output = fixture.run_with(&[], Some(&prefix_file), None);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("install prefix is not a directory"),
        "{}",
        stderr(&output)
    );
    assert!(!fixture.target.exists());

    fs::write(fixture.home.join(".tacet"), "file").unwrap();
    let output = fixture.run(&["--check"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("not a directory"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn systemd_unit_and_env_template_are_safe_and_unit_verifies_when_available() {
    let root = repo_root();
    let unit = fs::read_to_string(root.join("deploy/tacet-daemon.service")).unwrap();
    let env_example = fs::read_to_string(root.join("deploy/tacet.env.example")).unwrap();
    let path_line = "Environment=\"PATH=%h/.local/bin:%h/.opencode/bin:%h/.cargo/bin:%h/.npm-global/bin:/usr/local/bin:/usr/bin:/bin\"";
    let env_file_line = "EnvironmentFile=%h/.config/tacet/tacet.env";
    assert!(unit.contains(env_file_line));
    assert!(unit.contains("ExecStart=%h/.local/bin/tacet-daemon"));
    assert!(unit.contains("Restart=on-failure"));
    assert!(unit.contains("WorkingDirectory=%h"));
    assert!(unit.contains(path_line));
    assert!(
        unit.find(path_line).unwrap() < unit.find(env_file_line).unwrap(),
        "Environment=PATH must appear before EnvironmentFile so tacet.env overrides win"
    );
    for text in [&unit, &env_example] {
        assert!(!text.contains("TACET_API_KEY=sk-"));
        assert!(!text.contains("/home/"));
        assert!(!text.contains("/Users/"));
        assert!(!text.contains("%h/.."));
    }
    assert!(env_example.contains("TACET_API_KEY=your_api_key_here"));

    let available = Command::new("systemd-analyze").arg("--version").output();
    let Ok(version) = available else {
        return;
    };
    assert!(version.status.success(), "systemd-analyze --version failed");

    let tmp = TempDir::new("unit");
    let home = tmp.path().join("home");
    fs::create_dir_all(home.join(".local/bin")).unwrap();
    fs::create_dir_all(home.join(".config/tacet")).unwrap();
    let fake_daemon = home.join(".local/bin/tacet-daemon");
    fs::write(&fake_daemon, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&fake_daemon, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        home.join(".config/tacet/tacet.env"),
        "TACET_API_KEY=placeholder\n",
    )
    .unwrap();
    let unit_copy = tmp.path().join("tacet-daemon.service");
    fs::copy(root.join("deploy/tacet-daemon.service"), &unit_copy).unwrap();
    let verify = Command::new("systemd-analyze")
        .args(["verify", "--man=no"])
        .arg(&unit_copy)
        .env("HOME", &home)
        .output()
        .unwrap();
    assert!(
        verify.status.success(),
        "systemd-analyze verify failed: {}",
        stderr(&verify)
    );
}
