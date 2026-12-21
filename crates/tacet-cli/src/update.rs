//! Verified self-update and rollback (`tacet update`).
//!
//! Downloads the latest Linux release archive and its `SHA256SUMS`, verifies
//! the archive digest before extracting, atomically swaps the current binary
//! while keeping the previous one as `<binary>.bak`, and restores that backup
//! on `--rollback`.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

const REPO: &str = "Adrienncl/tacet";
const RELEASE_ASSET: &str = "tacet-x86_64-unknown-linux-gnu.tar.gz";
const CHECKSUM_ASSET: &str = "SHA256SUMS";
const BACKUP_SUFFIX: &str = ".bak";

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UpdateOptions {
    pub rollback: bool,
    pub check: bool,
}

pub(crate) fn print_help() {
    println!(
        "Usage: tacet update [--check | --rollback]\n  --check     Check whether a newer release is available (read-only)\n  --rollback  Restore the previous binary saved by the last update\n  -h, --help  Show this help\nDownloads the latest Linux x86_64 release archive, verifies {CHECKSUM_ASSET}, swaps the binary atomically and keeps the previous one as {BACKUP_SUFFIX}. Restart the daemon after updating if it is running."
    );
}

pub(crate) fn parse_options(args: &[String]) -> Result<UpdateOptions, String> {
    let mut options = UpdateOptions::default();
    for arg in args {
        match arg.as_str() {
            "--rollback" => options.rollback = true,
            "--check" => options.check = true,
            value => return Err(format!("unknown option '{value}'")),
        }
    }
    if options.rollback && options.check {
        return Err("--rollback and --check cannot be combined".to_string());
    }
    Ok(options)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}
fn verify_checksum(bytes: &[u8], expected_hex: &str) -> Result<(), String> {
    let actual = sha256_hex(bytes);
    let expected = expected_hex
        .trim()
        .trim_start_matches('*')
        .to_ascii_lowercase();
    if !expected.is_empty() && actual == expected {
        Ok(())
    } else {
        Err(format!(
            "checksum mismatch: expected {expected}, got {actual}"
        ))
    }
}

fn parse_checksums(text: &str, asset: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        let valid = hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit());
        (name == asset && valid).then(|| hash.to_ascii_lowercase())
    })
}

fn backup_path(target: &Path) -> PathBuf {
    let mut path = target.as_os_str().to_os_string();
    path.push(BACKUP_SUFFIX);
    PathBuf::from(path)
}

/// Writes the new binary next to the target, keeps the old binary as a backup
/// and swaps the new one into place. Refuses to touch anything when the write
/// or permissions step fails.
fn atomic_install(target: &Path, new_bytes: &[u8]) -> Result<PathBuf, String> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = target
        .file_name()
        .ok_or_else(|| "target path has no file name".to_string())?
        .to_string_lossy();
    let temp = parent.join(format!(".{file_name}.update-{}.tmp", std::process::id()));
    let backup = backup_path(target);
    let write_result = fs::File::create(&temp)
        .and_then(|mut file| {
            use std::io::Write as _;
            file.write_all(new_bytes)?;
            file.sync_all()
        })
        .map_err(|err| format!("write temporary binary `{}`: {err}", temp.display()));
    if let Err(err) = write_result {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(target)
            .map(|meta| meta.permissions().mode())
            .unwrap_or(0o755)
            | 0o111;
        if let Err(err) = fs::set_permissions(&temp, fs::Permissions::from_mode(mode)) {
            let _ = fs::remove_file(&temp);
            return Err(format!("make temporary binary executable: {err}"));
        }
    }
    let had_target = target.exists();
    if had_target {
        if let Err(err) = fs::rename(target, &backup) {
            let _ = fs::remove_file(&temp);
            return Err(format!("backup previous binary: {err}"));
        }
    }
    if let Err(err) = fs::rename(&temp, target) {
        if had_target {
            let _ = fs::rename(&backup, target);
        }
        let _ = fs::remove_file(&temp);
        return Err(format!("replace binary: {err}"));
    }
    Ok(backup)
}

#[cfg(test)]
fn install_verified(
    target: &Path,
    new_bytes: &[u8],
    expected_sha: &str,
) -> Result<PathBuf, String> {
    verify_checksum(new_bytes, expected_sha)?;
    atomic_install(target, new_bytes)
}
fn rollback_binary(target: &Path) -> Result<(), String> {
    let backup = backup_path(target);
    if !backup.is_file() {
        return Err(format!("no backup binary found at `{}`", backup.display()));
    }
    fs::rename(&backup, target).map_err(|err| format!("restore backup binary: {err}"))
}
async fn fetch_latest_tag(client: &reqwest::Client) -> Result<String, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let response = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|err| format!("query latest release: {err}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "query latest release: GitHub returned HTTP {}",
            response.status()
        ));
    }
    let body: serde_json::Value = response
        .json()
        .await
        .map_err(|err| format!("parse latest release: {err}"))?;
    body.get("tag_name")
        .and_then(serde_json::Value::as_str)
        .filter(|tag| !tag.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "latest release has no tag_name".to_string())
}

async fn download(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|err| format!("download `{url}`: {err}"))?;
    if !response.status().is_success() {
        return Err(format!("download `{url}`: HTTP {}", response.status()));
    }
    response
        .bytes()
        .await
        .map(|bytes| bytes.to_vec())
        .map_err(|err| format!("read `{url}`: {err}"))
}
fn extract_binary_from_archive(archive: &[u8]) -> Result<Vec<u8>, String> {
    let dir = env::temp_dir().join(format!("tacet_update_extract_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|err| format!("create extraction dir: {err}"))?;
    let archive_path = dir.join(RELEASE_ASSET);
    let result = (|| {
        fs::write(&archive_path, archive).map_err(|err| format!("write archive: {err}"))?;
        let output = Command::new("tar")
            .arg("-xzf")
            .arg(&archive_path)
            .arg("-C")
            .arg(&dir)
            .output()
            .map_err(|err| format!("run tar: {err}"))?;
        if !output.status.success() {
            return Err(format!(
                "extract archive: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        fs::read(dir.join("tacet")).map_err(|err| format!("read extracted binary: {err}"))
    })();
    let _ = fs::remove_dir_all(&dir);
    result
}

async fn run_inner(args: &[String]) -> Result<(), String> {
    let options = parse_options(args).map_err(|err| format!("{err}\nTry `tacet update --help`"))?;
    let target = env::current_exe().map_err(|err| format!("locate current binary: {err}"))?;

    if options.rollback {
        rollback_binary(&target)?;
        println!("Rolled back `{}` to the previous binary.", target.display());
        return Ok(());
    }
    let client = reqwest::Client::builder()
        .user_agent(format!("tacet/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|err| format!("build HTTP client: {err}"))?;
    let latest = fetch_latest_tag(&client).await?;
    if options.check {
        let current = format!("v{}", env!("CARGO_PKG_VERSION"));
        if latest.trim_start_matches('v') == current.trim_start_matches('v') {
            println!("Tacet is up to date ({latest}).");
        } else {
            println!("Update available: {latest} (current {current}).");
        }
        return Ok(());
    }
    let base = format!("https://github.com/{REPO}/releases/download/{latest}");
    let sums = download(&client, &format!("{base}/{CHECKSUM_ASSET}")).await?;
    let checksums = String::from_utf8_lossy(&sums);
    let expected = parse_checksums(&checksums, RELEASE_ASSET)
        .ok_or_else(|| format!("no checksum entry for {RELEASE_ASSET} in {CHECKSUM_ASSET}"))?;
    let archive = download(&client, &format!("{base}/{RELEASE_ASSET}")).await?;
    verify_checksum(&archive, &expected)?;
    let binary = extract_binary_from_archive(&archive)?;
    let backup = atomic_install(&target, &binary)?;
    println!(
        "Updated `{}` to {latest}. Previous binary saved at `{}`. Restart the daemon to use the new binary.",
        target.display(),
        backup.display()
    );
    Ok(())
}

pub(crate) async fn run(args: &[String]) -> i32 {
    match run_inner(args).await {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("Erreur : {err}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn temp_target(label: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("tacet_update_{label}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.join("tacet")
    }

    #[test]
    fn rejects_checksum_mismatch_without_touching_installed_binary() {
        let target = temp_target("mismatch");
        fs::write(&target, b"old-binary").unwrap();
        let err =
            install_verified(&target, b"new-binary", &sha256_hex(b"other-binary")).unwrap_err();
        assert!(err.contains("checksum mismatch"));
        assert_eq!(fs::read(&target).unwrap(), b"old-binary");
        assert!(!backup_path(&target).exists());
        let _ = fs::remove_dir_all(target.parent().unwrap());
    }
    #[test]
    fn atomic_upgrade_replaces_binary_and_keeps_backup() {
        let target = temp_target("upgrade");
        fs::write(&target, b"old-binary").unwrap();
        let new_bytes = b"new-binary";
        let backup = install_verified(&target, new_bytes, &sha256_hex(new_bytes)).unwrap();
        assert_eq!(fs::read(&target).unwrap(), new_bytes);
        assert_eq!(fs::read(&backup).unwrap(), b"old-binary");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(
                fs::metadata(&target).unwrap().permissions().mode() & 0o111,
                0
            );
        }
        let _ = fs::remove_dir_all(target.parent().unwrap());
    }
    #[test]
    fn rollback_restores_previous_binary() {
        let target = temp_target("rollback");
        fs::write(&target, b"old-binary").unwrap();
        let new_bytes = b"new-binary";
        install_verified(&target, new_bytes, &sha256_hex(new_bytes)).unwrap();
        rollback_binary(&target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"old-binary");
        assert!(!backup_path(&target).exists());
        let _ = fs::remove_dir_all(target.parent().unwrap());
    }
    #[test]
    fn parses_checksum_entry_for_asset() {
        let sums = format!(
            "{}  another.tar.gz\n{}  {RELEASE_ASSET}\n",
            sha256_hex(b"other"),
            sha256_hex(b"asset")
        );
        assert_eq!(
            parse_checksums(&sums, RELEASE_ASSET),
            Some(sha256_hex(b"asset"))
        );
        assert_eq!(parse_checksums(&sums, "missing.tar.gz"), None);
    }
}
