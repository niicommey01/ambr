//! `ambr service install` and `uninstall`: run the daemon as a systemd service.

use crate::{db, SYSTEM_DATA_DIR};
use std::ffi::CStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

type Error = Box<dyn std::error::Error + Send + Sync>;

const UNIT: &str = include_str!("../contrib/ambr.service");
const UNIT_PATH: &str = "/etc/systemd/system/ambr.service";
const BINARY: &str = "/usr/local/bin/ambr";
const EXEC_START: &str = "ExecStart=/usr/local/bin/ambr daemon";

struct User {
    uid: u32,
    gid: u32,
    home: PathBuf,
}

pub fn install() -> Result<(), Error> {
    require_root("install")?;
    if !Path::new("/run/systemd/system").is_dir() {
        return Err("this system does not use systemd; run `ambr daemon` as root instead".into());
    }
    let user = invoking_user();

    install_binary()?;
    let database = Path::new(SYSTEM_DATA_DIR).join("ambr.db");
    if let (Some(user), false) = (&user, database.exists()) {
        match import_history(user, &database) {
            Ok(true) => println!("Copied your existing history to {}", database.display()),
            Ok(false) => {}
            Err(e) => eprintln!("Could not copy your existing history, starting fresh: {e}"),
        }
    }

    // Keep access for users who installed earlier.
    let mut uids = allowed_uids(&fs::read_to_string(UNIT_PATH).unwrap_or_default());
    uids.extend(user.iter().map(|u| u.uid));
    uids.sort_unstable();
    uids.dedup();
    fs::write(UNIT_PATH, unit(&uids))?;
    fs::set_permissions(UNIT_PATH, fs::Permissions::from_mode(0o644))?;

    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "ambr.service"])?;
    systemctl(&["restart", "ambr.service"])?;
    println!("ambr is now recording in the background.");
    if user.is_some() {
        println!("Run `ambr` as your normal user to see it.");
    } else {
        println!("Only root can read it. To add yourself, run this with sudo from your account.");
    }
    Ok(())
}

pub fn uninstall() -> Result<(), Error> {
    require_root("uninstall")?;
    if !Path::new(UNIT_PATH).exists() {
        return Err("the ambr service is not installed".into());
    }
    systemctl(&["disable", "--now", "ambr.service"])?;
    fs::remove_file(UNIT_PATH)?;
    systemctl(&["daemon-reload"])?;
    println!("Removed the service. {BINARY} and the history in {SYSTEM_DATA_DIR} were kept.");
    Ok(())
}

/// Write a consistent copy of this user's database to `path`. Run by `install` as the
/// user, so that root never opens files the user controls.
pub async fn export_history(path: &Path) -> Result<(), Error> {
    let pool = db::open(&crate::default_db_path()?).await?;
    sqlx::query("VACUUM INTO ?")
        .bind(path.to_str().ok_or("path is not UTF-8")?)
        .execute(&pool)
        .await?;
    Ok(())
}

fn require_root(command: &str) -> Result<(), Error> {
    if crate::is_root() {
        Ok(())
    } else {
        Err(format!("this needs root: sudo ambr service {command}").into())
    }
}

/// The user who ran sudo.
fn invoking_user() -> Option<User> {
    let uid: u32 = std::env::var("SUDO_UID").ok()?.parse().ok()?;
    if uid == 0 {
        return None;
    }
    // SAFETY: getpwuid returns null or a valid entry that lives until the next call, and
    // nothing else in this single-threaded command calls it.
    unsafe {
        let entry = libc::getpwuid(uid).as_ref()?;
        let home = CStr::from_ptr(entry.pw_dir).to_str().ok()?;
        Some(User {
            uid,
            gid: entry.pw_gid,
            home: home.into(),
        })
    }
}

fn install_binary() -> Result<(), Error> {
    let current = std::env::current_exe()?;
    if current == Path::new(BINARY) {
        return Ok(());
    }
    // Rename into place: a running binary cannot be written to.
    let new = format!("{BINARY}.new");
    fs::create_dir_all("/usr/local/bin")?;
    fs::copy(&current, &new)?;
    fs::set_permissions(&new, fs::Permissions::from_mode(0o755))?;
    fs::rename(&new, BINARY)?;
    println!("Installed {BINARY}");
    Ok(())
}

/// Copy the user's own database to the system location. Returns false if there is none.
fn import_history(user: &User, database: &Path) -> Result<bool, Error> {
    let dir = user.home.join(".local/share/ambr");
    if !dir.join("ambr.db").exists() {
        return Ok(false);
    }
    let export = dir.join(format!("export-{}.db", std::process::id()));
    let status = Command::new(BINARY)
        .args(["service", "export-history"])
        .arg(&export)
        .env_clear()
        .env("HOME", &user.home)
        .current_dir("/")
        .gid(user.gid)
        .uid(user.uid)
        .status()?;
    if !status.success() {
        return Err("the export failed".into());
    }
    crate::create_private_dir(Path::new(SYSTEM_DATA_DIR))?;
    let copied = fs::copy(&export, database);
    let _ = fs::remove_file(&export);
    if let Err(e) = copied {
        let _ = fs::remove_file(database);
        return Err(e.into());
    }
    fs::set_permissions(database, fs::Permissions::from_mode(0o600))?;
    Ok(true)
}

fn unit(uids: &[u32]) -> String {
    let args: String = uids.iter().map(|u| format!(" --allow-uid {u}")).collect();
    UNIT.replace(EXEC_START, &format!("{EXEC_START}{args}"))
}

fn allowed_uids(unit: &str) -> Vec<u32> {
    unit.lines()
        .filter_map(|line| line.strip_prefix(EXEC_START))
        .flat_map(str::split_whitespace)
        .filter_map(|word| word.parse().ok())
        .collect()
}

fn systemctl(args: &[&str]) -> Result<(), Error> {
    let status = Command::new("systemctl").args(args).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`systemctl {}` failed", args.join(" ")).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_remembers_who_has_access() {
        let text = unit(&[1000, 1001]);
        assert!(text.contains(
            "\nExecStart=/usr/local/bin/ambr daemon --allow-uid 1000 --allow-uid 1001\n"
        ));
        assert_eq!(allowed_uids(&text), [1000, 1001]);
        assert!(allowed_uids(&unit(&[])).is_empty());
    }
}
