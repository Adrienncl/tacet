use std::env;
use std::fs;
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
            "tacet_privacy_guard_test_{label}_{}_{ts}_{seq}",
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

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn track(repo: &Path, rel: &str, content: &str) {
    let path = repo.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
    git(repo, &["add", "--", rel]);
}

struct Fixture {
    tmp: TempDir,
    repo: PathBuf,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let tmp = TempDir::new(label);
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        Self { tmp, repo }
    }

    fn track(&self, rel: &str, content: &str) {
        track(&self.repo, rel, content);
    }

    fn run(&self) -> Output {
        Command::new("sh")
            .arg(repo_root().join("scripts/privacy-guard.sh"))
            .current_dir(&self.repo)
            .output()
            .unwrap()
    }

    fn assert_clean(&self) {
        let output = self.run();
        assert!(
            output.status.success(),
            "expected clean fixture, got stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stderr.is_empty());
    }

    fn assert_blocked(&self, expected_path: &str, forbidden_value: &str) -> String {
        let output = self.run();
        assert!(
            !output.status.success(),
            "expected privacy guard failure for {expected_path}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            stderr.contains(expected_path),
            "expected {expected_path} in stderr: {stderr}"
        );
        assert!(
            !stderr.contains(forbidden_value),
            "privacy guard leaked matched value in stderr: {stderr}"
        );
        stderr
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.tmp.path());
    }
}

#[test]
fn allows_synthetic_placeholders() {
    let fixture = Fixture::new("clean");
    fixture.track(
        ".env.example",
        "TACET_API_KEY=your_api_key_here\nTACET_API_BASE_URL=https://example.com/v1\n",
    );
    fixture.track(
        "docs/guide.md",
        "Contact user@example.com, loopback 127.0.0.1, test docs 192.0.2.10.\nUse Authorization: Bearer <token> and the `tacet_session` cookie name only.\n",
    );
    fixture.track("src/lib.rs", "pub fn main() {}\n");
    fixture.assert_clean();
}

#[test]
fn blocks_tracked_env_file() {
    let fixture = Fixture::new("dotenv");
    let synthetic_value = "synthetic_env_value_not_real";
    fixture.track(".env", &format!("TACET_API_KEY={synthetic_value}\n"));
    fixture.assert_blocked(".env", synthetic_value);
}

#[test]
fn allows_env_example_next_to_blocked_env() {
    let fixture = Fixture::new("env_example");
    fixture.track(".env.example", "TACET_API_KEY=your_api_key_here\n");
    fixture.assert_clean();

    fixture.track(".env", "TACET_API_KEY=synthetic_env_value_not_real\n");
    fixture.assert_blocked(".env", "synthetic_env_value_not_real");
}

#[test]
fn blocks_tracked_runtime_artifacts() {
    let fixture = Fixture::new("runtime");
    fixture.track("state.sqlite", "synthetic database bytes");
    fixture.assert_blocked("state.sqlite", "synthetic database bytes");

    let fixture = Fixture::new("runtime_tacet");
    fixture.track(".tacet/api-token", "synthetic token placeholder");
    fixture.assert_blocked(".tacet/api-token", "synthetic token placeholder");

    let fixture = Fixture::new("runtime_log");
    fixture.track("eval.log", "synthetic eval output");
    fixture.assert_blocked("eval.log", "synthetic eval output");
}

#[test]
fn blocks_tracked_sqlite_journal_sidecars() {
    for name in [
        "state.db-journal",
        "state.sqlite-journal",
        "state.sqlite3-journal",
    ] {
        let fixture = Fixture::new("journal");
        fixture.track(name, "synthetic journal bytes");
        fixture.assert_blocked(name, "synthetic journal bytes");
    }
}

#[test]
fn blocks_secret_in_path_with_colon_without_leaking_value() {
    let fixture = Fixture::new("colon_path");
    let synthetic_token = format!("{}{}", "ghp_", "abcdefghijklmnopqrstuvwxyz0123456789");
    fixture.track("docs/a:b.md", &format!("token {synthetic_token}\n"));
    fixture.assert_blocked("docs/a:b.md:1", &synthetic_token);

    let fixture = Fixture::new("colon_path_email");
    let synthetic_email = format!("{}{}", "someone@", "personal.test");
    fixture.track("docs/c:d.md", &format!("contact {synthetic_email}\n"));
    fixture.assert_blocked("docs/c:d.md:1", &synthetic_email);
}

#[test]
fn blocks_personal_home_path() {
    let fixture = Fixture::new("home");
    let synthetic_path = format!("/{}/alice/work", "home");
    fixture.track("docs/leak.md", &format!("Path: {synthetic_path}\n"));
    fixture.assert_blocked("docs/leak.md:1", "alice");
}

#[test]
fn blocks_real_looking_synthetic_token_fixture() {
    let fixture = Fixture::new("token");
    let synthetic_token = format!("{}{}", "ghp_", "abcdefghijklmnopqrstuvwxyz0123456789");
    fixture.track("docs/leak.md", &format!("token {synthetic_token}\n"));
    fixture.assert_blocked("docs/leak.md:1", &synthetic_token);
}

#[test]
fn blocks_private_key_header() {
    let fixture = Fixture::new("private_key");
    let header = format!("-----BEGIN {} PRIVATE KEY-----", "RSA");
    fixture.track("docs/leak.md", &format!("{header}\n"));
    fixture.assert_blocked("docs/leak.md:1", "PRIVATE KEY");
}

#[test]
fn blocks_private_ip_address() {
    let fixture = Fixture::new("private_ip");
    let private_ip = format!("{}.1.2.3", "192.168");
    fixture.track("docs/leak.md", &format!("host {private_ip}\n"));
    fixture.assert_blocked("docs/leak.md:1", &private_ip);
}

#[test]
fn blocks_personal_email_address() {
    let fixture = Fixture::new("email");
    let synthetic_email = format!("{}{}", "someone@", "personal.test");
    fixture.track("docs/leak.md", &format!("contact {synthetic_email}\n"));
    fixture.assert_blocked("docs/leak.md:1", &synthetic_email);
}

#[test]
fn scans_github_workflow_ci_definition() {
    let fixture = Fixture::new("ci_workflow");
    let synthetic_token = format!("{}{}", "ghp_", "abcdefghijklmnopqrstuvwxyz0123456789");
    fixture.track(
        ".github/workflows/ci.yml",
        &format!("name: CI\nenv:\n  SYNTHETIC_TOKEN: {synthetic_token}\n"),
    );
    fixture.assert_blocked(".github/workflows/ci.yml:3", &synthetic_token);
}

#[test]
fn blocks_extended_tokens_bearer_headers_and_session_cookies() {
    let cases = [
        (
            "token-ghs",
            format!("token {}{}", "ghs_", "abcdefghijklmnopqrstuvwxyz0123456789"),
            "ghs_",
        ),
        (
            "token-npm",
            format!("token {}{}", "npm_", "abcdefghijklmnopqrstuvwxyz0123456789"),
            "npm_",
        ),
        (
            "token-stripe",
            format!("key {}{}", "sk_live_", "abcdefghijklmnop1234567890"),
            "sk_live_",
        ),
        (
            "token-hf",
            format!("token {}{}", "hf_", "abcdefghijklmnopqrstuvwxyz0123456789"),
            "hf_",
        ),
    ];
    for (label, token, forbidden) in cases {
        let fixture = Fixture::new(label);
        fixture.track("docs/leak.md", &format!("{token}\n"));
        fixture.assert_blocked("docs/leak.md:1", forbidden);
    }

    let cookie = format!(
        "{}{}",
        "tacet_session=", "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    );
    let fixture = Fixture::new("cookie");
    fixture.track(
        "docs/snippet.md",
        &format!("Set-Cookie: {cookie}; HttpOnly; SameSite=Strict\n"),
    );
    fixture.assert_blocked("docs/snippet.md:1", cookie.split_once('=').unwrap().1);

    let session = format!("{}{}", "session=", "0123456789abcdef0123456789abcdef");
    let fixture = Fixture::new("cookie_header");
    fixture.track(
        "src/handler.rs",
        &format!("let header = \"Cookie: {session}\";\n"),
    );
    fixture.assert_blocked("src/handler.rs:1", session.split_once('=').unwrap().1);

    let bearer = format!("{}{}", "Bearer ", "abcdefghijklmnopqrstuvwxyz0123456789");
    let fixture = Fixture::new("bearer");
    fixture.track("docs/leak.md", &format!("Authorization: {bearer}\n"));
    fixture.assert_blocked("docs/leak.md:1", bearer.split_once(' ').unwrap().1);
}
