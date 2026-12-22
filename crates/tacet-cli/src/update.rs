//! Verified self-update and rollback (`tacet update`).
//!
//! Downloads the latest Linux release archive for the current architecture
//! (x86_64 or aarch64) and its `SHA256SUMS`, verifies the archive digest before
//! extracting, atomically installs both `tacet` and `tacet-daemon` next to each
//! other while keeping the previous binaries as `<binary>.bak`, and restores
//! them together on `--rollback`.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

const REPO: &str = "Adrienncl/tacet";
const X86_64_ASSET: &str = "tacet-x86_64-unknown-linux-gnu.tar.gz";
const AARCH64_ASSET: &str = "tacet-aarch64-unknown-linux-gnu.tar.gz";
const CHECKSUM_ASSET: &str = "SHA256SUMS";
const BACKUP_SUFFIX: &str = ".bak";
const TACET_BIN: &str = "tacet";
const DAEMON_BIN: &str = "tacet-daemon";

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UpdateOptions {
    pub rollback: bool,
    pub check: bool,
}

pub(crate) fn print_help() {
    println!(
        "Usage: tacet update [--check | --rollback]\n  --check     Check whether a newer release is available (read-only)\n  --rollback  Restore the previous tacet and tacet-daemon binaries saved by the last update\n  -h, --help  Show this help\nDownloads the latest Linux release archive matching the current architecture (x86_64 or aarch64), verifies {CHECKSUM_ASSET}, atomically installs both tacet and tacet-daemon next to each other, and keeps the previous binaries as <binary>{BACKUP_SUFFIX}. Restart the daemon after updating if it is running."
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

fn release_asset_for_arch(arch: &str) -> Result<&'static str, String> {
    match arch {
        "x86_64" => Ok(X86_64_ASSET),
        "aarch64" => Ok(AARCH64_ASSET),
        other => Err(format!(
            "unsupported architecture `{other}`: Tacet prebuilt updates are only available for Linux x86_64 and aarch64"
        )),
    }
}

fn current_archive_asset() -> Result<&'static str, String> {
    if env::consts::OS != "linux" {
        return Err(format!(
            "unsupported operating system `{}`: Tacet prebuilt updates are only available for Linux",
            env::consts::OS
        ));
    }
    release_asset_for_arch(env::consts::ARCH)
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

fn daemon_target_for(tacet_target: &Path) -> Result<PathBuf, String> {
    let parent = tacet_target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Ok(parent.join(DAEMON_BIN))
}

fn unique_temp_path(target: &Path, label: &str) -> Result<PathBuf, String> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = target
        .file_name()
        .ok_or_else(|| format!("target path `{}` has no file name", target.display()))?
        .to_string_lossy();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!(
        ".{file_name}.{label}-{}-{seq}.tmp",
        std::process::id()
    )))
}

/// Writes a new binary next to its target with executable permissions.
fn stage_binary(target: &Path, new_bytes: &[u8]) -> Result<PathBuf, String> {
    let temp = unique_temp_path(target, "update")?;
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
    Ok(temp)
}

/// Atomically installs a set of binaries next to their targets, backing up the
/// previous binaries as `<binary>.bak`. If any staging, backup or replace step
/// fails, all earlier targets and backups are restored and temporary files are
/// removed.
fn install_binaries(entries: &[(&Path, &[u8])]) -> Result<Vec<PathBuf>, String> {
    let mut temps = Vec::with_capacity(entries.len());
    for (target, bytes) in entries {
        match stage_binary(target, bytes) {
            Ok(temp) => temps.push(temp),
            Err(err) => {
                for temp in &temps {
                    let _ = fs::remove_file(temp);
                }
                return Err(err);
            }
        }
    }

    let backups: Vec<PathBuf> = entries
        .iter()
        .map(|(target, _)| backup_path(target))
        .collect();
    let had_targets: Vec<bool> = entries.iter().map(|(target, _)| target.exists()).collect();
    let mut backed_up = vec![false; entries.len()];

    for (index, (target, _)) in entries.iter().enumerate() {
        if !had_targets[index] {
            continue;
        }
        if let Err(err) = fs::rename(target, &backups[index]) {
            for rollback_index in (0..index).rev() {
                if backed_up[rollback_index] {
                    let _ = fs::rename(&backups[rollback_index], entries[rollback_index].0);
                }
            }
            for temp in &temps {
                let _ = fs::remove_file(temp);
            }
            return Err(format!(
                "backup previous binary `{}`: {err}",
                target.display()
            ));
        }
        backed_up[index] = true;
    }

    let mut moved = vec![false; entries.len()];
    for (index, (target, _)) in entries.iter().enumerate() {
        if let Err(err) = fs::rename(&temps[index], target) {
            for rollback_index in 0..entries.len() {
                if moved[rollback_index] {
                    let _ = fs::remove_file(entries[rollback_index].0);
                } else {
                    let _ = fs::remove_file(&temps[rollback_index]);
                }
                if backed_up[rollback_index] {
                    let _ = fs::rename(&backups[rollback_index], entries[rollback_index].0);
                }
            }
            return Err(format!("replace binary `{}`: {err}", target.display()));
        }
        moved[index] = true;
    }
    Ok(backups)
}

/// Restores every `<binary>.bak` over its target atomically as one transaction.
fn rollback_binaries(targets: &[&Path]) -> Result<(), String> {
    let backups: Vec<PathBuf> = targets.iter().map(|target| backup_path(target)).collect();
    for (target, backup) in targets.iter().zip(&backups) {
        if !backup.is_file() {
            return Err(format!(
                "no backup binary found at `{}` for `{}`",
                backup.display(),
                target.display()
            ));
        }
    }

    let mut old_paths: Vec<Option<PathBuf>> = vec![None; targets.len()];
    for (index, target) in targets.iter().enumerate() {
        if !target.exists() {
            continue;
        }
        let old_path = unique_temp_path(target, "rollback")?;
        if let Err(err) = fs::rename(target, &old_path) {
            for rollback_index in 0..index {
                if let Some(saved) = old_paths[rollback_index].take() {
                    let _ = fs::rename(saved, targets[rollback_index]);
                }
            }
            return Err(format!(
                "move current binary `{}` aside: {err}",
                target.display()
            ));
        }
        old_paths[index] = Some(old_path);
    }

    let mut restored = vec![false; targets.len()];
    for (index, target) in targets.iter().enumerate() {
        if let Err(err) = fs::rename(&backups[index], target) {
            for restored_index in 0..index {
                if restored[restored_index] {
                    let _ = fs::rename(targets[restored_index], &backups[restored_index]);
                }
            }
            for rollback_index in 0..targets.len() {
                if let Some(saved) = old_paths[rollback_index].take() {
                    let _ = fs::rename(saved, targets[rollback_index]);
                }
            }
            return Err(format!(
                "restore backup binary `{}`: {err}",
                target.display()
            ));
        }
        restored[index] = true;
    }

    for old_path in old_paths.into_iter().flatten() {
        let _ = fs::remove_file(old_path);
    }
    Ok(())
}

#[cfg(test)]
fn install_verified(
    target: &Path,
    new_bytes: &[u8],
    expected_sha: &str,
) -> Result<PathBuf, String> {
    verify_checksum(new_bytes, expected_sha)?;
    let backups = install_binaries(&[(target, new_bytes)])?;
    backups
        .into_iter()
        .next()
        .ok_or_else(|| "missing backup path".to_string())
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

#[derive(Debug)]
struct ExtractedBinaries {
    tacet: Vec<u8>,
    daemon: Vec<u8>,
}

fn extract_binaries_from_archive(archive: &[u8]) -> Result<ExtractedBinaries, String> {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = env::temp_dir().join(format!("tacet_update_extract_{}_{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|err| format!("create extraction dir: {err}"))?;
    let archive_path = dir.join("release.tar.gz");
    let result = (|| {
        fs::write(&archive_path, archive).map_err(|err| format!("write archive: {err}"))?;
        let output = Command::new("tar")
            .arg("-xzf")
            .arg(&archive_path)
            .arg("-C")
            .arg(&dir)
            .arg(TACET_BIN)
            .arg(DAEMON_BIN)
            .output()
            .map_err(|err| format!("run tar: {err}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stderr = stderr.trim();
            if !dir.join(TACET_BIN).is_file() {
                return Err(format!("archive is missing `{TACET_BIN}` binary: {stderr}"));
            }
            if !dir.join(DAEMON_BIN).is_file() {
                return Err(format!(
                    "archive is missing `{DAEMON_BIN}` binary: {stderr}"
                ));
            }
            return Err(format!("extract archive: {stderr}"));
        }
        let tacet = fs::read(dir.join(TACET_BIN))
            .map_err(|err| format!("read extracted `{TACET_BIN}` binary: {err}"))?;
        let daemon = fs::read(dir.join(DAEMON_BIN))
            .map_err(|err| format!("read extracted `{DAEMON_BIN}` binary: {err}"))?;
        Ok(ExtractedBinaries { tacet, daemon })
    })();
    let _ = fs::remove_dir_all(&dir);
    result
}

async fn run_inner(args: &[String]) -> Result<(), String> {
    let options = parse_options(args).map_err(|err| format!("{err}\nTry `tacet update --help`"))?;
    let target = env::current_exe().map_err(|err| format!("locate current binary: {err}"))?;
    let daemon_target = daemon_target_for(&target)?;

    if options.rollback {
        rollback_binaries(&[&target, &daemon_target])?;
        println!(
            "Rolled back `{}` and `{}` to the previous binaries.",
            target.display(),
            daemon_target.display()
        );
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
    let asset = current_archive_asset()?;
    let base = format!("https://github.com/{REPO}/releases/download/{latest}");
    let sums = download(&client, &format!("{base}/{CHECKSUM_ASSET}")).await?;
    let checksums = String::from_utf8_lossy(&sums);
    let expected = parse_checksums(&checksums, asset)
        .ok_or_else(|| format!("no checksum entry for {asset} in {CHECKSUM_ASSET}"))?;
    let archive = download(&client, &format!("{base}/{asset}")).await?;
    verify_checksum(&archive, &expected)?;
    let binaries = extract_binaries_from_archive(&archive)?;
    let backups = install_binaries(&[
        (&target, &binaries.tacet),
        (&daemon_target, &binaries.daemon),
    ])?;
    println!(
        "Updated `{}` and `{}` to {latest}. Previous binaries saved at `{}` and `{}`. Restart the daemon to use the new binaries.",
        target.display(),
        daemon_target.display(),
        backups[0].display(),
        backups[1].display()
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

    fn temp_dir(label: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("tacet_update_{label}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn temp_target(label: &str) -> PathBuf {
        temp_dir(label).join(TACET_BIN)
    }

    fn make_archive(label: &str, entries: &[(&str, &[u8])]) -> (PathBuf, Vec<u8>) {
        let dir = temp_dir(label);
        for (name, bytes) in entries {
            fs::write(dir.join(name), bytes).unwrap();
        }
        let archive = dir.join("archive.tar.gz");
        let mut command = Command::new("tar");
        command.arg("-czf").arg(&archive).arg("-C").arg(&dir);
        for (name, _) in entries {
            command.arg(name);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "tar failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let bytes = fs::read(&archive).unwrap();
        (dir, bytes)
    }

    #[test]
    fn selects_release_asset_per_architecture_and_rejects_unsupported() {
        assert_eq!(
            release_asset_for_arch("x86_64").unwrap(),
            "tacet-x86_64-unknown-linux-gnu.tar.gz"
        );
        assert_eq!(
            release_asset_for_arch("aarch64").unwrap(),
            "tacet-aarch64-unknown-linux-gnu.tar.gz"
        );
        for arch in ["i686", "arm", "riscv64", "unknown"] {
            let err = release_asset_for_arch(arch).unwrap_err();
            assert!(err.contains("unsupported architecture"), "{err}");
            assert!(err.contains(arch), "{err}");
            assert!(err.contains("x86_64") && err.contains("aarch64"), "{err}");
        }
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
        rollback_binaries(&[&target]).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"old-binary");
        assert!(!backup_path(&target).exists());
        let _ = fs::remove_dir_all(target.parent().unwrap());
    }

    #[test]
    fn parses_checksum_entry_for_asset() {
        let sums = format!(
            "{}  {X86_64_ASSET}\n{}  {AARCH64_ASSET}\n",
            sha256_hex(b"x86"),
            sha256_hex(b"arm64")
        );
        assert_eq!(
            parse_checksums(&sums, X86_64_ASSET),
            Some(sha256_hex(b"x86"))
        );
        assert_eq!(
            parse_checksums(&sums, AARCH64_ASSET),
            Some(sha256_hex(b"arm64"))
        );
        let sums = format!(
            "{}  another.tar.gz\n{}  {X86_64_ASSET}\n",
            sha256_hex(b"other"),
            sha256_hex(b"asset")
        );
        assert_eq!(
            parse_checksums(&sums, X86_64_ASSET),
            Some(sha256_hex(b"asset"))
        );
        assert_eq!(parse_checksums(&sums, "missing.tar.gz"), None);
    }

    #[test]
    fn extracts_both_binaries_and_refuses_archive_missing_daemon() {
        let (dir, archive) = make_archive(
            "extract_both",
            &[(TACET_BIN, b"tacet-bytes"), (DAEMON_BIN, b"daemon-bytes")],
        );
        let extracted = extract_binaries_from_archive(&archive).unwrap();
        assert_eq!(extracted.tacet, b"tacet-bytes");
        assert_eq!(extracted.daemon, b"daemon-bytes");
        let _ = fs::remove_dir_all(dir);

        let (dir, archive) = make_archive("extract_missing_daemon", &[(TACET_BIN, b"tacet-bytes")]);
        let err = extract_binaries_from_archive(&archive).unwrap_err();
        assert!(err.contains("tacet-daemon"), "{err}");
        assert!(err.contains("missing"), "{err}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn dual_install_and_rollback_keep_backups_and_executable_permissions() {
        let dir = temp_dir("dual");
        let tacet = dir.join(TACET_BIN);
        let daemon = dir.join(DAEMON_BIN);
        fs::write(&tacet, b"old-tacet").unwrap();
        fs::write(&daemon, b"old-daemon").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tacet, fs::Permissions::from_mode(0o755)).unwrap();
            fs::set_permissions(&daemon, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let backups =
            install_binaries(&[(&tacet, b"new-tacet"), (&daemon, b"new-daemon")]).unwrap();
        assert_eq!(backups, vec![backup_path(&tacet), backup_path(&daemon)]);
        assert_eq!(fs::read(&tacet).unwrap(), b"new-tacet");
        assert_eq!(fs::read(&daemon).unwrap(), b"new-daemon");
        assert_eq!(fs::read(backup_path(&tacet)).unwrap(), b"old-tacet");
        assert_eq!(fs::read(backup_path(&daemon)).unwrap(), b"old-daemon");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(
                fs::metadata(&tacet).unwrap().permissions().mode() & 0o111,
                0
            );
            assert_ne!(
                fs::metadata(&daemon).unwrap().permissions().mode() & 0o111,
                0
            );
        }

        rollback_binaries(&[&tacet, &daemon]).unwrap();
        assert_eq!(fs::read(&tacet).unwrap(), b"old-tacet");
        assert_eq!(fs::read(&daemon).unwrap(), b"old-daemon");
        assert!(!backup_path(&tacet).exists());
        assert!(!backup_path(&daemon).exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(
                fs::metadata(&tacet).unwrap().permissions().mode() & 0o111,
                0
            );
            assert_ne!(
                fs::metadata(&daemon).unwrap().permissions().mode() & 0o111,
                0
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_second_backup_restores_first_binary_and_removes_temp_files() {
        let dir = temp_dir("dual_failure");
        let tacet = dir.join(TACET_BIN);
        let daemon = dir.join(DAEMON_BIN);
        fs::write(&tacet, b"old-tacet").unwrap();
        fs::write(&daemon, b"old-daemon").unwrap();
        // A non-empty directory at the daemon backup path makes its backup rename fail
        // after the first binary has already been backed up.
        let blocked_backup = backup_path(&daemon);
        fs::create_dir_all(blocked_backup.join("nested")).unwrap();

        let err =
            install_binaries(&[(&tacet, b"new-tacet"), (&daemon, b"new-daemon")]).unwrap_err();
        assert!(err.contains("backup previous binary"), "{err}");
        assert_eq!(fs::read(&tacet).unwrap(), b"old-tacet");
        assert_eq!(fs::read(&daemon).unwrap(), b"old-daemon");
        assert!(!backup_path(&tacet).exists());
        let temp_files: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(temp_files.is_empty(), "leftover temp files: {temp_files:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rollback_requires_both_backups_before_touching_any_binary() {
        let dir = temp_dir("rollback_missing");
        let tacet = dir.join(TACET_BIN);
        let daemon = dir.join(DAEMON_BIN);
        fs::write(&tacet, b"current-tacet").unwrap();
        fs::write(&daemon, b"current-daemon").unwrap();
        fs::write(backup_path(&tacet), b"old-tacet").unwrap();

        let err = rollback_binaries(&[&tacet, &daemon]).unwrap_err();
        assert!(err.contains("tacet-daemon.bak"), "{err}");
        assert_eq!(fs::read(&tacet).unwrap(), b"current-tacet");
        assert_eq!(fs::read(&daemon).unwrap(), b"current-daemon");
        assert_eq!(fs::read(backup_path(&tacet)).unwrap(), b"old-tacet");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn daemon_target_is_sibling_of_tacet_binary() {
        let target = Path::new("/opt/tacet/bin/tacet");
        assert_eq!(
            daemon_target_for(target).unwrap(),
            Path::new("/opt/tacet/bin/tacet-daemon")
        );
        assert_eq!(
            daemon_target_for(Path::new("tacet")).unwrap(),
            Path::new("./tacet-daemon")
        );
    }

    #[test]
    fn parse_options_rejects_conflicting_or_unknown_flags() {
        assert!(parse_options(&["--rollback".to_string(), "--check".to_string()]).is_err());
        assert!(parse_options(&["--bogus".to_string()]).is_err());
        assert_eq!(
            parse_options(&["--rollback".to_string()]).unwrap(),
            UpdateOptions {
                rollback: true,
                check: false
            }
        );
        assert_eq!(
            parse_options(&["--check".to_string()]).unwrap(),
            UpdateOptions {
                rollback: false,
                check: true
            }
        );
    }
}
