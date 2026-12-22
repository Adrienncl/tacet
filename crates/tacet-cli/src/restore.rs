//! Guided SQLite restore (`tacet restore`).
//!
//! Validates the backup, asks for confirmation unless `--yes` is passed, saves
//! a safety backup of the current database and restores atomically. Errors
//! never echo database contents and are bounded in length.

use std::io::{self, Write};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RestoreOptions {
    pub backup: PathBuf,
    pub database: PathBuf,
    pub yes: bool,
}

pub(crate) fn print_help() {
    println!(
        "Usage: tacet restore --backup <path> --database <path> [--yes]\n  --backup <path>    Verified SQLite backup to restore\n  --database <path>  Target SQLite database (stop the daemon first)\n  --yes              Skip the interactive confirmation\n  -h, --help         Show this help\nValidates backup readability, integrity and schema version, saves a safety backup of the current database, then restores atomically. Never run against a live daemon."
    );
}

fn bounded_argument(raw: &str) -> String {
    raw.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(80)
        .collect()
}

fn required_path(value: Option<&String>, label: &str) -> Result<PathBuf, String> {
    let value = value.ok_or_else(|| format!("missing required option {label}"))?;
    if value.trim().is_empty() {
        return Err(format!("option {label} requires a non-empty path"));
    }
    Ok(PathBuf::from(value))
}

pub(crate) fn parse_options(args: &[String]) -> Result<RestoreOptions, String> {
    let mut backup: Option<String> = None;
    let mut database: Option<String> = None;
    let mut yes = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--backup" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--backup requires a value".to_string())?;
                if backup.replace(value.clone()).is_some() {
                    return Err("--backup specified more than once".to_string());
                }
                index += 2;
            }
            "--database" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| "--database requires a value".to_string())?;
                if database.replace(value.clone()).is_some() {
                    return Err("--database specified more than once".to_string());
                }
                index += 2;
            }
            "--yes" => {
                yes = true;
                index += 1;
            }
            other => {
                return Err(format!("unknown option '{}'", bounded_argument(other)));
            }
        }
    }
    Ok(RestoreOptions {
        backup: required_path(backup.as_ref(), "--backup")?,
        database: required_path(database.as_ref(), "--database")?,
        yes,
    })
}

fn confirm() -> bool {
    eprint!("Restaurer cette sauvegarde ? La base actuelle sera sauvegardée [y/N] ");
    let _ = io::stderr().flush();
    let mut line = String::new();
    if io::stdin().read_line(&mut line).unwrap_or(0) == 0 {
        return false;
    }
    matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes" | "o" | "oui"
    )
}

fn run_inner(args: &[String]) -> Result<(), String> {
    let options =
        parse_options(args).map_err(|err| format!("{err}\nTry `tacet restore --help`"))?;
    let info = tacet_store::verify_backup(&options.backup)
        .map_err(|err| format!("sauvegarde invalide : {err}"))?;
    println!("Sauvegarde vérifiée : schéma v{}.", info.schema_version);
    if !options.yes && !confirm() {
        return Err("restauration annulée".to_string());
    }
    let report = tacet_store::restore_backup(&options.backup, &options.database)
        .map_err(|err| format!("restauration refusée : {err}"))?;
    println!("Restauration terminée (schéma v{}).", report.schema_version);
    if let Some(safety_backup) = report.safety_backup {
        println!("Sauvegarde de sécurité : {}", safety_backup.display());
    }
    if report.schema_version < tacet_store::SCHEMA_VERSION {
        println!(
            "Les migrations en attente seront appliquées à la prochaine ouverture (avec sauvegarde automatique)."
        );
    }
    println!(
        "Prochaines étapes : redémarrez le daemon s'il était arrêté, puis vérifiez la santé et les données restaurées."
    );
    Ok(())
}

pub(crate) fn run(args: &[String]) -> i32 {
    match run_inner(args) {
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
    use std::fs;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn parses_required_paths_and_yes_flag() {
        let parsed = parse_options(&args(&[
            "--backup",
            "backup.sqlite",
            "--database",
            "target.sqlite",
            "--yes",
        ]))
        .unwrap();
        assert_eq!(parsed.backup, PathBuf::from("backup.sqlite"));
        assert_eq!(parsed.database, PathBuf::from("target.sqlite"));
        assert!(parsed.yes);
    }

    #[test]
    fn rejects_missing_duplicate_empty_and_unknown_options() {
        assert!(parse_options(&args(&["--backup", "a.sqlite"])).is_err());
        assert!(parse_options(&args(&["--database", "b.sqlite"])).is_err());
        assert!(parse_options(&args(&[
            "--backup",
            "a",
            "--backup",
            "b",
            "--database",
            "c"
        ]))
        .is_err());
        assert!(parse_options(&args(&["--backup", "", "--database", "c"])).is_err());
        assert!(parse_options(&args(&["--backup"])).is_err());
        assert!(parse_options(&args(&["--backup", "a", "--database", "b", "--unknown"])).is_err());
    }

    #[test]
    fn rejects_non_regular_backup_without_touching_target() {
        let dir = std::env::temp_dir().join(format!(
            "tacet_restore_dir_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target.sqlite");
        fs::write(&target, b"keep-me").unwrap();
        let err = run_inner(&args(&[
            "--backup",
            dir.to_str().unwrap(),
            "--database",
            target.to_str().unwrap(),
            "--yes",
        ]))
        .unwrap_err();
        assert!(err.contains("sauvegarde invalide"));
        assert_eq!(fs::read(&target).unwrap(), b"keep-me");
        let _ = fs::remove_dir_all(&dir);
    }
}
