use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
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
            "tacet_healthcheck_test_{label}_{}_{ts}_{seq}",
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

fn script_path() -> PathBuf {
    repo_root().join("scripts/healthcheck.sh")
}

fn write_executable(path: &Path, content: &str) {
    fs::write(path, content).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct Fixture {
    tmp: TempDir,
    fake_bin: PathBuf,
    home: PathBuf,
    socket_path: PathBuf,
    _listener: UnixListener,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let tmp = TempDir::new(label);
        let fake_bin = tmp.path().join("fake-bin");
        fs::create_dir_all(&fake_bin).unwrap();
        write_executable(
            &fake_bin.join("socat"),
            r#"#!/bin/sh
printf '%s\n' '{"ok":true,"health":{"state":"ready"}}'
"#,
        );
        write_executable(
            &fake_bin.join("jq"),
            r#"#!/bin/sh
if [ "${1:-}" = "-e" ]; then
    exit "${FAKE_JQ_CHECK:-0}"
fi
if [ "${1:-}" = "-r" ]; then
    printf '%s\n' "${FAKE_JQ_STATE:-ready}"
    exit 0
fi
exit 1
"#,
        );
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let socket_path = tmp.path().join("daemon.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        Self {
            tmp,
            fake_bin,
            home,
            socket_path,
            _listener: listener,
        }
    }

    fn run(&self, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
        let path = format!(
            "{}:{}",
            self.fake_bin.display(),
            env::var("PATH").unwrap_or_default()
        );
        let mut command = Command::new("/bin/sh");
        command
            .arg(script_path())
            .args(args)
            .env("HOME", &self.home)
            .env("PATH", path)
            .env("TACET_DAEMON_SOCKET", &self.socket_path)
            .env_remove("FAKE_JQ_CHECK")
            .env_remove("FAKE_JQ_STATE")
            .env_remove("TACET_HEALTHCHECK_TIMEOUT_SECS");
        for (key, value) in extra_env {
            command.env(key, value);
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

#[test]
fn script_syntax_help_and_deploy_units_are_safe() {
    let syntax = Command::new("sh")
        .arg("-n")
        .arg(script_path())
        .output()
        .unwrap();
    assert!(syntax.status.success(), "sh -n failed: {}", stderr(&syntax));

    let fixture = Fixture::new("help");
    for flag in ["--help", "-h"] {
        let output = fixture.run(&[flag], &[]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert!(stdout(&output).contains("Usage: scripts/healthcheck.sh"));
        assert!(stdout(&output).contains("TACET_DAEMON_SOCKET"));
    }
    let unknown = fixture.run(&["--bogus"], &[]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(stderr(&unknown).contains("unknown argument"));

    let root = repo_root();
    let service = fs::read_to_string(root.join("deploy/tacet-healthcheck.service")).unwrap();
    let timer = fs::read_to_string(root.join("deploy/tacet-healthcheck.timer")).unwrap();
    assert!(service.contains("Type=oneshot"));
    assert!(service.contains("ExecStart=%h/.config/tacet/healthcheck.sh"));
    assert!(timer.contains("Unit=tacet-healthcheck.service"));
    assert!(timer.contains("OnUnitActiveSec=5min"));
    assert!(timer.contains("WantedBy=timers.target"));
    for text in [&service, &timer] {
        assert!(!text.contains("/home/"));
        assert!(!text.contains("/Users/"));
        assert!(!text.contains("%h/.."));
    }
}

#[test]
fn healthcheck_succeeds_on_ready_reply_and_fails_on_missing_socket_or_bad_state() {
    let fixture = Fixture::new("live");
    let output = fixture.run(&[], &[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(stdout(&output).contains("ok: daemon is ready"));

    let busy = fixture.run(&[], &[("FAKE_JQ_STATE", "busy")]);
    assert_eq!(busy.status.code(), Some(0), "{}", stderr(&busy));
    assert!(stdout(&busy).contains("ok: daemon is busy"));

    let missing = fixture.run(&[], &[("TACET_DAEMON_SOCKET", "/nonexistent/tacet.sock")]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr(&missing).contains("not found or not a socket"));

    let unhealthy = fixture.run(&[], &[("FAKE_JQ_CHECK", "1")]);
    assert_eq!(unhealthy.status.code(), Some(1));
    assert!(stderr(&unhealthy).contains("unhealthy or invalid"));

    let bad_timeout = fixture.run(&[], &[("TACET_HEALTHCHECK_TIMEOUT_SECS", "abc")]);
    assert_eq!(bad_timeout.status.code(), Some(2));
    assert!(stderr(&bad_timeout).contains("positive integer"));

    let zero_timeout = fixture.run(&[], &[("TACET_HEALTHCHECK_TIMEOUT_SECS", "0")]);
    assert_eq!(zero_timeout.status.code(), Some(2));
    assert!(stderr(&zero_timeout).contains("positive integer"));

    let missing_socket = fixture.tmp.path().join("absent.sock");
    let absent = fixture.run(
        &[],
        &[("TACET_DAEMON_SOCKET", missing_socket.to_str().unwrap())],
    );
    assert_eq!(absent.status.code(), Some(1));
    assert!(stderr(&absent).contains("not found or not a socket"));
}

#[test]
fn deploy_healthcheck_units_verify_when_systemd_analyze_is_available() {
    let available = Command::new("systemd-analyze").arg("--version").output();
    let Ok(version) = available else {
        return;
    };
    assert!(version.status.success(), "systemd-analyze --version failed");

    let root = repo_root();
    let tmp = TempDir::new("units");
    let home = tmp.path().join("home");
    fs::create_dir_all(home.join(".config/tacet")).unwrap();
    write_executable(
        &home.join(".config/tacet/healthcheck.sh"),
        "#!/bin/sh\nexit 0\n",
    );
    let service_copy = tmp.path().join("tacet-healthcheck.service");
    let timer_copy = tmp.path().join("tacet-healthcheck.timer");
    fs::copy(root.join("deploy/tacet-healthcheck.service"), &service_copy).unwrap();
    fs::copy(root.join("deploy/tacet-healthcheck.timer"), &timer_copy).unwrap();
    let verify = Command::new("systemd-analyze")
        .args(["verify", "--man=no"])
        .arg(&service_copy)
        .arg(&timer_copy)
        .env("HOME", &home)
        .output()
        .unwrap();
    assert!(
        verify.status.success(),
        "systemd-analyze verify failed: {}",
        stderr(&verify)
    );
}
