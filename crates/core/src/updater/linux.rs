use super::Update;
use anyhow::{Context, Result, ensure};
use std::{
    ffi::{CString, OsString},
    fs,
    io::{Read, Seek, SeekFrom},
    os::unix::{ffi::OsStrExt, fs::{MetadataExt, OpenOptionsExt, PermissionsExt}},
    path::{Path, PathBuf},
};

#[derive(serde::Serialize, serde::Deserialize)]
struct Handoff {
    current: PathBuf,
    profile: PathBuf,
    update: Update,
    parent: u32,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Transaction {
    installed: PathBuf,
    profile: PathBuf,
    previous_sha256: String,
    candidate_sha256: String,
    archive_sha256: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallIdentity {
    #[serde(default = "install_format_version")]
    format_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_recovery_hash")]
    recovery_sha256: Option<String>,
    previous_sha256: String,
    candidate_sha256: String,
    previous_dir_inode: String,
    candidate_dir_inode: String,
    #[serde(default)]
    profile: Option<PathBuf>,
    #[serde(default)]
    previous_tree_sha256: Option<String>,
    #[serde(default)]
    candidate_tree_sha256: Option<String>,
}

fn install_format_version() -> u32 { 1 }

fn deserialize_recovery_hash<'de, D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Option<String>, D::Error> {
    <String as serde::Deserialize>::deserialize(deserializer).map(Some)
}

fn verify_journal_recovery(identity: &InstallIdentity) -> Result<()> {
    if let Some(expected) = &identity.recovery_sha256 {
        ensure!(file_sha256(Path::new("/proc/self/exe"))? == *expected,
            "Журнал создан другим помощником восстановления");
    }
    Ok(())
}

pub fn prepare_interrupted_install(stage: &Path, installed: &Path, profile: &Path) -> Result<()> {
    prepare_install_with_locks(stage, installed, profile, 9, 6).map(|_| ())
}

fn prepare_install_with_locks(
    stage: &Path, installed: &Path, profile: &Path, directory: i32, lease: i32,
) -> Result<Vec<fs::File>> {
    let owner = unsafe { libc::geteuid() };
    let parent = installed.parent().context("Нет родительского каталога установки")?;
    let candidate = stage.join("videodock");
    ensure!(
        installed.is_absolute() && installed.file_name().is_some_and(|name| name == "videodock")
            && parent.ends_with(".local/lib") && parent.canonicalize()? == parent
            && stage.parent() == Some(parent) && stage.canonicalize()? == stage
            && stage.file_name().is_some_and(|name| {
                let name = name.as_encoded_bytes();
                name.starts_with(b".videodock-install.") || name.starts_with(b".videodock-preparing-install.")
            })
            && profile.is_absolute() && profile.canonicalize()? == profile
            && !profile.starts_with(stage) && !profile.starts_with(installed),
        "Небезопасные пути установки или профиля"
    );
    let parent_info = fs::symlink_metadata(parent)?;
    let stage_info = fs::symlink_metadata(stage)?;
    let profile_info = fs::symlink_metadata(profile)?;
    ensure!(
        parent_info.is_dir() && parent_info.uid() == owner && parent_info.mode() & 0o022 == 0
            && stage_info.is_dir() && !stage_info.file_type().is_symlink()
            && stage_info.uid() == owner && stage_info.mode() & 0o777 == 0o700
            && stage_info.dev() == parent_info.dev()
            && profile_info.is_dir() && !profile_info.file_type().is_symlink()
            && profile_info.uid() == owner && profile_info.mode() & 0o022 == 0,
        "Небезопасный каталог установки или профиля"
    );
    let lock_path = profile.join("state.lock");
    let lock_info = fs::symlink_metadata(&lock_path)?;
    ensure!(
        lock_info.is_file() && !lock_info.file_type().is_symlink()
            && lock_info.uid() == owner && lock_info.nlink() == 1,
        "Небезопасная блокировка профиля"
    );
    for (fd, expected) in [(directory, &parent_info), (lease, &lock_info)] {
        let actual = fs::metadata(format!("/proc/self/fd/{fd}"))
            .context("Нет переданной блокировки")?;
        ensure!(actual.dev() == expected.dev() && actual.ino() == expected.ino(),
            "Переданная блокировка не соответствует пути");
        ensure!(unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == 0,
            "Установка или профиль заняты");
    }
    let mut versions = Vec::new();
    let mut guards = Vec::new();
    for path in [installed, candidate.as_path()] {
        let info = fs::symlink_metadata(path)?;
        ensure!(info.is_dir() && !info.file_type().is_symlink() && path.canonicalize()? == path
            && info.uid() == owner && info.mode() & 0o022 == 0 && info.dev() == parent_info.dev(),
            "Небезопасный каталог версии");
        let binary = path.join("videodock");
        let file = fs::symlink_metadata(&binary)?;
        ensure!(file.is_file() && !file.file_type().is_symlink() && file.uid() == owner
            && file.nlink() == 1 && file.len() <= 512 * 1024 * 1024,
            "Небезопасный файл версии");
        guards.push(fs::OpenOptions::new().write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(&binary)
            .context("Версия запущена или недоступна")?);
        versions.push((info.ino(), file_sha256(&binary)?, super::macos::snapshot_digest(path)?));
    }
    ensure!(versions[0].0 != versions[1].0, "Неоднозначные каталоги установки");
    super::macos::snapshot_profile(stage, profile)?;
    let recovery_sha256 = file_sha256(Path::new("/proc/self/exe"))?;
    certify_journal_recovery(parent, &recovery_sha256)?;
    let identity = InstallIdentity {
        format_version: install_format_version(),
        recovery_sha256: Some(recovery_sha256),
        previous_sha256: versions[0].1.clone(),
        candidate_sha256: versions[1].1.clone(),
        previous_dir_inode: versions[0].0.to_string(),
        candidate_dir_inode: versions[1].0.to_string(),
        profile: Some(profile.to_path_buf()),
        previous_tree_sha256: Some(versions[0].2.clone()),
        candidate_tree_sha256: Some(versions[1].2.clone()),
    };
    let journal = fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
        .open(stage.join("installation.json"))?;
    serde_json::to_writer(&journal, &identity)?;
    journal.sync_all()?;
    fs::File::open(stage)?.sync_all()?;
    Ok(guards)
}

pub fn inspect_interrupted_install(stage: &Path, installed: &Path) -> Result<&'static str> {
    let parent = installed.parent().context("Нет родительского каталога установки")?;
    let directory = fs::File::open(parent)?;
    directory.try_lock().context("Установка занята другим процессом")?;
    inspect_install_locked(stage, installed, b".videodock-install.").map(|(phase, _)| phase)
}

fn inspect_install_locked(stage: &Path, installed: &Path, prefix: &[u8]) -> Result<(&'static str, InstallIdentity)> {
    inspect_install_locked_inner(stage, installed, prefix, false)
}

fn inspect_install_locked_inner(stage: &Path, installed: &Path, prefix: &[u8], allow_damaged_candidate: bool) -> Result<(&'static str, InstallIdentity)> {
    let owner = unsafe { libc::geteuid() };
    let parent = installed.parent().context("Нет родительского каталога установки")?;
    ensure!(
        installed.is_absolute() && installed.file_name().is_some_and(|name| name == "videodock")
            && parent.ends_with(".local/lib") && parent.canonicalize()? == parent
            && stage.parent() == Some(parent) && stage.canonicalize()? == stage
            && stage.file_name().is_some_and(|name| name.as_encoded_bytes().starts_with(prefix)),
        "Небезопасные пути установки"
    );
    let parent_info = fs::symlink_metadata(parent)?;
    let stage_info = fs::symlink_metadata(stage)?;
    ensure!(
        parent_info.is_dir() && parent_info.uid() == owner && parent_info.mode() & 0o022 == 0
            && stage_info.is_dir() && !stage_info.file_type().is_symlink()
            && stage_info.uid() == owner && stage_info.mode() & 0o777 == 0o700
            && stage_info.dev() == parent_info.dev(),
        "Небезопасный каталог установки"
    );
    let journal = stage.join("installation.json");
    let info = fs::symlink_metadata(&journal)?;
    ensure!(
        info.is_file() && !info.file_type().is_symlink() && info.uid() == owner
            && info.nlink() == 1 && info.mode() & 0o777 == 0o600 && info.len() <= 4096,
        "Небезопасный журнал установки"
    );
    let identity: InstallIdentity = serde_json::from_slice(&fs::read(journal)?)?;
    ensure!(identity.format_version == install_format_version(),
        "Неподдерживаемая версия журнала установки");
    ensure!(identity.recovery_sha256.as_ref().is_none_or(|hash| hash.len() == 64
        && hash.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))),
        "Неверная контрольная сумма помощника восстановления");
    let previous: u64 = identity.previous_dir_inode.parse()?;
    let candidate: u64 = identity.candidate_dir_inode.parse()?;
    ensure!(previous != candidate, "Неоднозначные каталоги установки");
    let staged = stage.join("videodock");
    let mut inodes = Vec::new();
    for path in [installed, staged.as_path()] {
        let info = fs::symlink_metadata(path)?;
        ensure!(
            info.is_dir() && !info.file_type().is_symlink() && path.canonicalize()? == path
                && info.uid() == owner && info.mode() & 0o022 == 0 && info.dev() == parent_info.dev(),
            "Небезопасный каталог версии"
        );
        if allow_damaged_candidate && path == installed && info.ino() == candidate {
            inodes.push(info.ino());
            continue;
        }
        let binary = path.join("videodock");
        let file = fs::symlink_metadata(&binary)?;
        ensure!(
            file.is_file() && !file.file_type().is_symlink() && file.uid() == owner
                && file.nlink() == 1 && file.len() <= 512 * 1024 * 1024,
            "Небезопасный файл версии"
        );
        let expected = if info.ino() == previous {
            &identity.previous_sha256
        } else if info.ino() == candidate {
            &identity.candidate_sha256
        } else {
            anyhow::bail!("Каталог не соответствует журналу");
        };
        ensure!(expected.len() == 64 && file_sha256(&binary)? == *expected, "Файл версии изменён");
        inodes.push(info.ino());
    }
    match inodes.as_slice() {
        [a, b] if *a == previous && *b == candidate => Ok(("before-exchange", identity)),
        [a, b] if *a == candidate && *b == previous => Ok(("after-exchange", identity)),
        _ => anyhow::bail!("Неоднозначное состояние установки"),
    }
}

pub fn export_install_previous(stage: &Path, installed: &Path, profile: &Path, destination: &Path) -> Result<()> {
    use std::io::Write;
    let parent = installed.parent().context("Нет родительского каталога установки")?;
    let directory = fs::File::open(parent)?;
    directory.try_lock().context("Установка занята другим процессом")?;
    let prefix: &[u8] = if stage.file_name().is_some_and(|name| name.as_bytes().starts_with(b".videodock-install.")) {
        b".videodock-install."
    } else {
        b".videodock-backup."
    };
    let (phase, identity) = inspect_install_locked_inner(stage, installed, prefix, true)?;
    ensure!(phase == "after-exchange", "Экспорт возможен только после обмена");
    ensure!(profile.is_absolute() && profile.canonicalize()? == profile
        && identity.profile.as_deref() == Some(profile), "Профиль не соответствует журналу");
    let _profile = RecoveryLease(Some(crate::engine::lock_profile(profile)
        .context("Профиль занят; экспорт отложен")?));
    let previous = stage.join("videodock");
    let _binary = fs::OpenOptions::new().write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(previous.join("videodock"))
        .context("Сохранённая версия запущена или недоступна")?;
    let expected = identity.previous_tree_sha256.as_deref()
        .filter(|hash| hash.len() == 64).context("Нет контрольной суммы прежней версии")?;
    ensure!(super::macos::snapshot_digest(&previous)? == expected, "Прежняя версия изменена");
    let output_parent = destination.parent().context("Нет родительского каталога экспорта")?;
    let info = fs::symlink_metadata(output_parent)?;
    ensure!(destination.is_absolute() && destination.file_name().is_some()
        && output_parent.canonicalize()? == output_parent && info.is_dir()
        && info.uid() == unsafe { libc::geteuid() } && info.mode() & 0o022 == 0
        && !destination.starts_with(stage) && !destination.starts_with(installed)
        && !destination.starts_with(profile), "Небезопасный путь экспорта");
    let export_id = file_sha256(&stage.join("installation.json"))?;
    match fs::symlink_metadata(destination) {
        Ok(info) => {
            let marker = destination.join(".videodock-export");
            let marker_info = fs::symlink_metadata(&marker)?;
            let profile_info = fs::symlink_metadata(destination.join("profile"))?;
            let owner = unsafe { libc::geteuid() };
            ensure!(info.is_dir() && !info.file_type().is_symlink() && info.uid() == owner
                && info.mode() & 0o777 == 0o700 && destination.canonicalize()? == destination
                && marker_info.is_file() && !marker_info.file_type().is_symlink()
                && marker_info.uid() == owner && marker_info.nlink() == 1
                && marker_info.mode() & 0o777 == 0o600 && marker_info.len() == 64
                && fs::read_to_string(marker)? == export_id
                && profile_info.is_dir() && !profile_info.file_type().is_symlink()
                && profile_info.uid() == owner, "Существующий экспорт изменён или небезопасен");
            ensure!(super::macos::snapshot_digest(&destination.join("application"))? == expected
                && super::macos::profile_matches_snapshot(stage, &destination.join("profile"))?,
                "Существующий экспорт изменён");
            fs::File::open(output_parent)?.sync_all()?;
            return Ok(());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let temporary = tempfile::Builder::new().prefix(".videodock-export-").tempdir_in(output_parent)?;
    fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700))?;
    super::macos::export_install_tree(&previous, &temporary.path().join("application"))?;
    ensure!(super::macos::snapshot_digest(&temporary.path().join("application"))? == expected
        && super::macos::snapshot_digest(&previous)? == expected, "Копия прежней версии повреждена");
    super::macos::export_profile_snapshot(stage, &temporary.path().join("profile"))?;
    ensure!(super::macos::profile_matches_snapshot(stage, &temporary.path().join("profile"))?,
        "Копия профиля повреждена");
    let mut marker = fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
        .open(temporary.path().join(".videodock-export"))?;
    write!(marker, "{export_id}")?;
    marker.sync_all()?;
    fs::File::open(temporary.path())?.sync_all()?;
    let source = CString::new(temporary.path().as_os_str().as_bytes())?;
    let target = CString::new(destination.as_os_str().as_bytes())?;
    ensure!(unsafe { libc::renameat2(libc::AT_FDCWD, source.as_ptr(), libc::AT_FDCWD,
        target.as_ptr(), libc::RENAME_NOREPLACE) } == 0,
        "Не удалось опубликовать экспорт: {}", std::io::Error::last_os_error());
    fs::File::open(output_parent)?.sync_all()?;
    Ok(())
}

pub fn restore_interrupted_install(stage: &Path, installed: &Path, profile: &Path) -> Result<()> {
    restore_interrupted_install_inner(stage, installed, profile, false)
}

fn restore_interrupted_install_inner(stage: &Path, installed: &Path, profile: &Path, automatic: bool) -> Result<()> {
    let parent = installed.parent().context("Нет родительского каталога установки")?;
    let name = stage.file_name().context("Нет имени транзакции")?.as_bytes();
    let (suffix, from_backup) = if let Some(suffix) = name.strip_prefix(b".videodock-install.") {
        (suffix, false)
    } else if let Some(suffix) = name.strip_prefix(b".videodock-backup.") {
        (suffix, true)
    } else {
        anyhow::bail!("Неверное имя транзакции");
    };
    ensure!(!suffix.is_empty() && stage.parent() == Some(parent), "Неверный путь транзакции");
    let mut archive_name = b".videodock-restored.".to_vec();
    archive_name.extend_from_slice(suffix);
    use std::os::unix::ffi::OsStringExt;
    let archive = parent.join(OsString::from_vec(archive_name));
    let mut pending_name = b".videodock-install.".to_vec();
    pending_name.extend_from_slice(suffix);
    let pending = parent.join(OsString::from_vec(pending_name));
    let directory = fs::File::open(parent)?;
    directory.try_lock().context("Установка занята другим процессом")?;
    if automatic {
        match fs::symlink_metadata(stage.join("committed")) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => anyhow::bail!("Подтверждённое обновление нельзя откатывать автоматически"),
            Err(error) => return Err(error.into()),
        }
    }
    let exists = |path: &Path| -> Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    };
    let source_exists = exists(stage)?;
    if from_backup {
        for entry in fs::read_dir(parent)? {
            let entry = entry?;
            if entry.file_name().as_bytes().starts_with(b".videodock-install.") {
                ensure!(!source_exists && entry.path() == pending, "Есть другая незавершённая установка");
            }
        }
    }
    let mut active = if source_exists {
        stage.to_path_buf()
    } else if from_backup && exists(&pending)? {
        pending.clone()
    } else {
        archive.clone()
    };
    let restored = active == archive;
    if !restored {
        ensure!(!exists(&archive)?, "Каталог восстановления уже занят");
    }
    let prefix: &[u8] = if restored { b".videodock-restored." }
        else if active == pending { b".videodock-install." }
        else { b".videodock-backup." };
    let (phase, identity) = inspect_install_locked(&active, installed, prefix)?;
    verify_journal_recovery(&identity)?;
    ensure!(!from_backup || active != stage || phase == "after-exchange",
        "Неоднозначное состояние резервной копии");
    ensure!(profile.is_absolute() && profile.canonicalize()? == profile
        && identity.profile.as_deref() == Some(profile), "Профиль не соответствует журналу");
    let _lease = crate::engine::lock_profile(profile)?;
    let profile_matches = super::macos::profile_matches_snapshot(&active, profile)?;
    if phase != "before-exchange" && !profile_matches {
        let preserved = preserve_changed_profile(&active, profile)
            .context("Профиль изменился; не удалось сохранить дополнительную копию")?;
        anyhow::bail!("Профиль изменился после снимка; копия сохранена: {}", preserved.display());
    }
    let open_binary = |path: &Path| fs::OpenOptions::new().write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(path.join("videodock"));
    let _installed_binary = open_binary(installed).context("Установленная версия запущена или недоступна")?;
    let _staged_binary = open_binary(&active.join("videodock")).context("Сохранённая версия запущена или недоступна")?;
    ensure!(!restored || phase == "before-exchange", "Неоднозначное состояние восстановления");
    let (previous, candidate) = if phase == "before-exchange" {
        (installed.to_path_buf(), active.join("videodock"))
    } else {
        (active.join("videodock"), installed.to_path_buf())
    };
    ensure!(
        identity.previous_tree_sha256.as_deref().is_some_and(|hash| hash.len() == 64)
            && identity.candidate_tree_sha256.as_deref().is_some_and(|hash| hash.len() == 64)
            && identity.previous_tree_sha256.as_deref() == Some(super::macos::snapshot_digest(&previous)?.as_str())
            && identity.candidate_tree_sha256.as_deref() == Some(super::macos::snapshot_digest(&candidate)?.as_str()),
        "Содержимое версии изменено или не подтверждено"
    );
    if from_backup && active == stage {
        let source = CString::new(stage.as_os_str().as_bytes())?;
        let target = CString::new(pending.as_os_str().as_bytes())?;
        let result = unsafe { libc::renameat2(libc::AT_FDCWD, source.as_ptr(), libc::AT_FDCWD, target.as_ptr(), libc::RENAME_NOREPLACE) };
        if result != 0 { return Err(std::io::Error::last_os_error().into()); }
        directory.sync_all()?;
        active = pending;
    }
    if phase == "after-exchange" {
        let left = CString::new(installed.as_os_str().as_bytes())?;
        let right = CString::new(active.join("videodock").as_os_str().as_bytes())?;
        let result = unsafe { libc::renameat2(libc::AT_FDCWD, left.as_ptr(), libc::AT_FDCWD, right.as_ptr(), libc::RENAME_EXCHANGE) };
        if result != 0 { return Err(std::io::Error::last_os_error().into()); }
    }
    fs::File::open(&active)?.sync_all()?;
    directory.sync_all()?;
    if !restored {
        let source = CString::new(active.as_os_str().as_bytes())?;
        let target = CString::new(archive.as_os_str().as_bytes())?;
        let result = unsafe { libc::renameat2(libc::AT_FDCWD, source.as_ptr(), libc::AT_FDCWD, target.as_ptr(), libc::RENAME_NOREPLACE) };
        if result != 0 { return Err(std::io::Error::last_os_error().into()); }
    }
    directory.sync_all()?;
    Ok(())
}

fn supported_installation(executable: &Path, home: &Path, flatpak: bool, arch: bool) -> bool {
    eligible_installation(executable, home, flatpak, arch)
        && verified_helper(executable).and_then(|(_, digest)| {
            verify_launch_entry(home, &digest)
        }).is_ok()
}

fn verify_launch_entry(home: &Path, current_digest: &str) -> Result<()> {
    let bin = home.join(".local/bin");
    let entry = bin.join("videodock");
    let owner = unsafe { libc::geteuid() };
    let directory = fs::symlink_metadata(&bin)?;
    let file = fs::symlink_metadata(&entry)?;
    ensure!(bin.canonicalize()? == bin && directory.is_dir() && directory.uid() == owner
        && directory.mode() & 0o022 == 0 && file.is_file() && file.uid() == owner
        && file.mode() & 0o7777 == 0o755 && file.nlink() == 1 && file.len() <= 512 * 1024 * 1024,
        "Небезопасная команда запуска VideoDock");
    let digest = file_sha256(&entry)?;
    if digest != current_digest {
        // After an automatic upgrade the stable entry may still be the previous journal-aware launcher.
        let lib = home.join(".local/lib");
        verify_journal_recovery_marker(&journal_recovery_dir(&lib, &digest)?)?;
        journal_recovery_snapshot(&lib, &digest)?;
    }
    Ok(())
}

fn eligible_installation(executable: &Path, home: &Path, flatpak: bool, arch: bool) -> bool {
    let owner = unsafe { libc::geteuid() };
    let Some(parent) = executable.parent() else {
        return false;
    };
    let (Ok(directory), Ok(file)) = (
        fs::symlink_metadata(parent),
        fs::symlink_metadata(executable),
    ) else {
        return false;
    };
    !flatpak
        && arch
        && home.canonicalize().ok().as_deref() == Some(home)
        && executable == home.join(".local/lib/videodock/videodock")
        && executable.canonicalize().ok().as_deref() == Some(executable)
        && directory.is_dir()
        && directory.uid() == owner
        && directory.mode() & 0o022 == 0
        && file.is_file()
        && file.uid() == owner
        && file.nlink() == 1
}

pub(super) fn automatic_updates_supported() -> bool {
    if !cfg!(target_arch = "x86_64") {
        return false;
    }
    let (Ok(executable), Some(home)) = (std::env::current_exe(), std::env::var_os("HOME")) else {
        return false;
    };
    supported_installation(
        &executable,
        Path::new(&home),
        crate::platform::flatpak(),
        Path::new("/etc/arch-release").is_file(),
    )
}

fn read_handoff(path: &Path, executable: &Path) -> Result<Handoff> {
    let owner = unsafe { libc::geteuid() };
    let updates = path.parent().context("Нет каталога обновлений")?;
    let profile = updates.parent().context("Нет каталога профиля")?;
    let file = fs::symlink_metadata(path)?;
    let updates_info = fs::symlink_metadata(updates)?;
    let profile_info = fs::symlink_metadata(profile)?;
    ensure!(
        path.is_absolute()
            && path.canonicalize()? == path
            && updates.file_name().is_some_and(|name| name == "updates")
            && file.is_file()
            && file.uid() == owner
            && file.mode() & 0o777 == 0o600
            && file.len() <= 65536
            && updates_info.is_dir()
            && updates_info.uid() == owner
            && updates_info.mode() & 0o077 == 0
            && profile_info.is_dir()
            && profile_info.uid() == owner
            && profile_info.mode() & 0o077 == 0,
        "Небезопасный журнал обновления"
    );
    let handoff: Handoff = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(
        handoff.parent > 1
            && handoff.parent <= i32::MAX as u32
            && handoff.profile == profile
            && handoff.current == executable
            && executable.canonicalize()? == executable,
        "Журнал относится к другому приложению"
    );
    let mut value = serde_json::to_value(&handoff.update)?;
    value["status"] = serde_json::json!("ready");
    ensure!(
        super::cached(profile, &value).is_some(),
        "Обновление не прошло проверку"
    );
    Ok(handoff)
}

const JOURNAL_RECOVERY_PROTOCOL: &[u8] = b"videodock-install-v1-strict-bound\n";

fn journal_recovery_dir(lib: &Path, digest: &str) -> Result<PathBuf> {
    let owner = unsafe { libc::geteuid() };
    ensure!(digest.len() == 64 && digest.bytes().all(|byte|
        byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "Неверная контрольная сумма помощника");
    let root = lib.join("videodock-recovery");
    let version = root.join(digest);
    for (path, private) in [(lib, false), (root.as_path(), true), (version.as_path(), true)] {
        let info = fs::symlink_metadata(path)?;
        ensure!(path.is_absolute() && path.canonicalize()? == path && info.is_dir()
            && info.uid() == owner && info.mode() & if private { 0o077 } else { 0o022 } == 0,
            "Небезопасный каталог помощника");
    }
    Ok(version)
}

fn journal_recovery_snapshot(lib: &Path, digest: &str) -> Result<fs::File> {
    let version = journal_recovery_dir(lib, digest)?;
    let helper = fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(version.join("videodock-recover"))?;
    let info = helper.metadata()?;
    ensure!(info.is_file() && info.uid() == unsafe { libc::geteuid() }
        && info.nlink() == 1 && info.mode() & 0o777 == 0o755
        && info.len() <= 512 * 1024 * 1024, "Небезопасный файл помощника");
    seal_recovery(helper, digest)
}

fn certify_journal_recovery(lib: &Path, digest: &str) -> Result<()> {
    use std::io::Write;
    let version = lib.join("videodock-recovery").join(digest);
    let _snapshot = journal_recovery_snapshot(lib, digest)?;
    let marker = version.join("install-v1-strict-bound");
    match fs::symlink_metadata(&marker) {
        Ok(_) => verify_journal_recovery_marker(&version)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut temporary = tempfile::NamedTempFile::new_in(&version)?;
            temporary.write_all(JOURNAL_RECOVERY_PROTOCOL)?;
            temporary.as_file().sync_all()?;
            temporary.persist_noclobber(&marker).map_err(|error| error.error)?;
        }
        Err(error) => return Err(error.into()),
    }
    fs::File::open(&version)?.sync_all()?;
    Ok(())
}

fn verify_journal_recovery_marker(version: &Path) -> Result<()> {
    let file = fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(version.join("install-v1-strict-bound"))?;
    let info = file.metadata()?;
    ensure!(info.is_file() && info.uid() == unsafe { libc::geteuid() } && info.nlink() == 1
        && info.mode() & 0o777 == 0o600 && info.len() == JOURNAL_RECOVERY_PROTOCOL.len() as u64,
        "Небезопасное подтверждение протокола");
    let mut contents = Vec::new();
    file.take(JOURNAL_RECOVERY_PROTOCOL.len() as u64 + 1).read_to_end(&mut contents)?;
    ensure!(contents == JOURNAL_RECOVERY_PROTOCOL, "Неподдерживаемый протокол восстановления");
    Ok(())
}

fn independent_helper(installed: &Path) -> Result<fs::File> {
    let (helper, digest) = verified_helper(installed)?;
    seal_recovery(helper, &digest)
}

fn verified_helper(installed: &Path) -> Result<(fs::File, String)> {
    use sha2::{Digest, Sha256};
    let owner = unsafe { libc::geteuid() };
    let installation = installed.parent().context("Нет каталога установки")?;
    let lib = installation.parent().context("Нет родительского каталога установки")?;
    ensure!(installed.is_absolute() && installed.file_name().is_some_and(|name| name == "videodock")
        && installation.file_name().is_some_and(|name| name == "videodock")
        && lib.ends_with(".local/lib"), "Неверный путь установки");
    let check_directory = |path: &Path, private: bool| -> Result<()> {
        let info = fs::symlink_metadata(path)?;
        ensure!(info.is_dir() && info.uid() == owner && path.canonicalize()? == path
            && info.mode() & if private { 0o077 } else { 0o022 } == 0,
            "Небезопасный каталог помощника");
        Ok(())
    };
    let open_helper = |path: &Path| -> Result<(fs::File, String)> {
        let mut file = fs::OpenOptions::new().read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(path)?;
        let info = file.metadata()?;
        ensure!(info.is_file() && info.uid() == owner && info.nlink() == 1
            && info.mode() & 0o777 == 0o755 && info.len() <= 512 * 1024 * 1024,
            "Небезопасный файл помощника");
        let mut hash = Sha256::new();
        let mut buffer = [0; 64 * 1024];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 { break; }
            hash.update(&buffer[..count]);
        }
        file.rewind()?;
        Ok((file, format!("{:x}", hash.finalize())))
    };
    check_directory(lib, false)?;
    check_directory(installation, false)?;
    let (bundled, digest) = open_helper(&installation.join("videodock-recover"))?;
    let root = lib.join("videodock-recovery");
    let version = root.join(&digest);
    check_directory(&root, true)?;
    check_directory(&version, true)?;
    let (helper, external_digest) = open_helper(&version.join("videodock-recover"))?;
    let bundled_info = bundled.metadata()?;
    let helper_info = helper.metadata()?;
    ensure!(digest == external_digest
        && (bundled_info.dev(), bundled_info.ino()) != (helper_info.dev(), helper_info.ino()),
        "Независимый помощник не соответствует установленной версии");
    Ok((helper, digest))
}

fn seal_recovery(mut helper: fs::File, digest: &str) -> Result<fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let name = CString::new("videodock-recover")?;
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    ensure!(fd >= 0, "Не удалось создать защищённую копию помощника: {}", std::io::Error::last_os_error());
    let mut snapshot = unsafe { fs::File::from_raw_fd(fd) };
    let copied = std::io::copy(&mut (&mut helper).take(512 * 1024 * 1024 + 1), &mut snapshot)?;
    ensure!(copied <= 512 * 1024 * 1024, "Файл помощника слишком велик");
    snapshot.set_permissions(fs::Permissions::from_mode(0o700))?;
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
    ensure!(unsafe { libc::fcntl(snapshot.as_raw_fd(), libc::F_ADD_SEALS, seals) } == 0,
        "Не удалось защитить копию помощника: {}", std::io::Error::last_os_error());
    let snapshot_path = PathBuf::from(format!("/proc/self/fd/{}", snapshot.as_raw_fd()));
    ensure!(file_sha256(&snapshot_path)? == digest, "Помощник изменился при копировании");
    snapshot.rewind()?;
    Ok(snapshot)
}

fn verify_running_helper(installed: &Path) -> Result<()> {
    use std::os::fd::AsRawFd;
    let helper = independent_helper(installed)?;
    let actual = fs::File::open("/proc/self/exe")?;
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
    let actual_seals = unsafe { libc::fcntl(actual.as_raw_fd(), libc::F_GET_SEALS) };
    ensure!(actual_seals >= 0 && actual_seals & seals == seals
        && file_sha256(Path::new("/proc/self/exe"))?
            == file_sha256(Path::new(&format!("/proc/self/fd/{}", helper.as_raw_fd())))?,
        "Установщик запущен не из проверенной защищённой копии");
    Ok(())
}

pub fn install_on_exit(archive: &Path, update: &Update, profile: &Path) -> Result<()> {
    use std::os::fd::AsRawFd;
    ensure!(automatic_updates_supported(), "Для автообновления требуется проверенная пользовательская установка Arch");
    let profile = profile.canonicalize()?;
    let current = std::env::current_exe()?.canonicalize()?;
    let helper = independent_helper(&current)?;
    ensure!(
        super::cache_path(&profile, &update.version)? == archive,
        "Неверный путь обновления"
    );
    let updates = profile.join("updates");
    let mut file = tempfile::Builder::new()
        .prefix(".handoff-")
        .tempfile_in(&updates)?;
    fs::set_permissions(file.path(), fs::Permissions::from_mode(0o600))?;
    serde_json::to_writer(
        &mut file,
        &Handoff {
            current: current.clone(),
            profile,
            update: update.clone(),
            parent: std::process::id(),
        },
    )?;
    file.as_file().sync_all()?;
    let (_, path) = file.keep()?;
    read_handoff(&path, &current)?;
    let log = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path.with_extension("log"))?;
    std::process::Command::new(format!("/proc/self/fd/{}", helper.as_raw_fd()))
        .arg("--apply-linux-update")
        .arg(path)
        .arg(current)
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()
        .context("Не удалось запустить установщик обновления")?;
    Ok(())
}

pub fn apply_update_helper(args: &[OsString]) -> Result<()> {
    apply_update_handoff(args)
}

fn apply_update_handoff(args: &[OsString]) -> Result<()> {
    use std::time::{Duration, Instant};
    ensure!(args.len() == 2, "Некорректный вызов установщика");
    let path = Path::new(&args[0]);
    let current = Path::new(&args[1]);
    let home = std::env::var_os("HOME").context("Нет домашнего каталога")?;
    ensure!(eligible_installation(current, Path::new(&home), crate::platform::flatpak(),
        Path::new("/etc/arch-release").is_file()), "Неподдерживаемая установка");
    verify_running_helper(current)?;
    let handoff = read_handoff(path, current)?;
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let result = unsafe { libc::kill(handoff.parent as libc::pid_t, 0) };
        if result != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "Приложение не завершилось вовремя"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    let handoff = read_handoff(path, current)?;
    let archive = super::cache_path(&handoff.profile, &handoff.update.version)?;
    let (_, digest) = verified_helper(current)?;
    verify_launch_entry(Path::new(&home), &digest)?;
    replace_pair_and_start(
        &archive,
        &handoff.update,
        current,
        &handoff.profile,
        Duration::from_secs(90),
    )
}

pub fn acknowledge_launch() -> Result<()> {
    let Some(stage) = std::env::var_os("VIDEODOCK_UPDATE_STAGE") else {
        return Ok(());
    };
    acknowledge(&std::env::current_exe()?, Path::new(&stage))
}

fn acknowledge(executable: &Path, stage: &Path) -> Result<()> {
    use std::io::Write;
    let owner = unsafe { libc::geteuid() };
    let stage_info = fs::symlink_metadata(stage)?;
    let executable_info = fs::symlink_metadata(executable)?;
    if stage.file_name().is_some_and(|name| name.as_encoded_bytes().starts_with(b".videodock-install.")) {
        let installed = executable.parent().context("Нет каталога установки")?;
        ensure!(executable.file_name().is_some_and(|name| name == "videodock")
            && executable.canonicalize()? == executable
            && executable_info.is_file() && executable_info.uid() == owner
            && inspect_install_locked(stage, installed, b".videodock-install.")?.0 == "after-exchange",
            "Небезопасное подтверждение обновления");
    } else {
        let backup = fs::symlink_metadata(stage.join("previous"))?;
        ensure!(
            executable.is_absolute()
                && executable.canonicalize()? == executable
                && executable_info.is_file()
                && executable_info.uid() == owner
                && stage.parent() == executable.parent()
                && stage.canonicalize()? == stage
                && stage
                    .file_name()
                    .is_some_and(|name| name.as_encoded_bytes().starts_with(b".videodock-update-"))
                && stage_info.is_dir()
                && stage_info.uid() == owner
                && stage_info.mode() & 0o777 == 0o700
                && backup.is_file()
                && backup.uid() == owner
                && backup.nlink() == 1,
            "Небезопасное подтверждение обновления"
        );
    }
    let mut marker = tempfile::NamedTempFile::new_in(stage)?;
    write!(marker, "{}", std::process::id())?;
    marker.as_file().sync_all()?;
    marker.persist_noclobber(stage.join("ready"))?;
    Ok(())
}

fn replace_binary(
    archive: &Path,
    update: &Update,
    installed: &Path,
    profile: &Path,
) -> Result<std::path::PathBuf> {
    use std::os::unix::fs::OpenOptionsExt;
    let parent = installed.parent().context("Нет каталога установки")?;
    let owner = unsafe { libc::geteuid() };
    let directory = fs::symlink_metadata(parent)?;
    let current = fs::symlink_metadata(installed)?;
    ensure!(
        installed.is_absolute()
            && parent.canonicalize()? == parent
            && directory.is_dir()
            && directory.uid() == owner
            && directory.mode() & 0o022 == 0
            && current.is_file()
            && !current.file_type().is_symlink()
            && current.uid() == owner
            && current.nlink() == 1,
        "Небезопасный путь установки"
    );
    let old_guard = fs::OpenOptions::new().write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(installed).context("Установленная программа запущена или недоступна")?;
    let guarded = old_guard.metadata()?;
    ensure!(current.dev() == guarded.dev() && current.ino() == guarded.ino(),
        "Установленная программа изменилась");
    let stage = tempfile::Builder::new()
        .prefix(".videodock-preparing-")
        .tempdir_in(parent)?;
    fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700))?;
    let candidate = stage.path().join("candidate");
    extract_binary(archive, update, &candidate)?;
    let _candidate_guard = fs::OpenOptions::new().write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(&candidate)?;
    super::macos::snapshot_profile(stage.path(), profile)?;
    let backup = stage.path().join("previous");
    fs::copy(installed, &backup)?;
    fs::File::open(&backup)?.sync_all()?;
    let previous_sha256 = file_sha256(&backup)?;
    ensure!(file_sha256(installed)? == previous_sha256, "Программа изменилась при создании копии");
    let transaction = Transaction {
        installed: installed.to_owned(),
        profile: profile.to_owned(),
        previous_sha256,
        candidate_sha256: file_sha256(&candidate)?,
        archive_sha256: update.sha256.to_ascii_lowercase(),
    };
    let mut journal = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(stage.path().join("transaction.json"))?;
    serde_json::to_writer(&mut journal, &transaction)?;
    journal.sync_all()?;
    fs::File::open(stage.path())?.sync_all()?;
    fs::File::open(parent)?.sync_all()?;
    // Retain recovery data even if replacement or the final directory sync fails.
    let preparing = stage.keep();
    let published = parent.join(format!(".videodock-update-{}", uuid::Uuid::new_v4()));
    use std::os::unix::ffi::OsStrExt;
    let source = std::ffi::CString::new(preparing.as_os_str().as_bytes())?;
    let destination = std::ffi::CString::new(published.as_os_str().as_bytes())?;
    if unsafe {
        libc::renameat2(libc::AT_FDCWD, source.as_ptr(), libc::AT_FDCWD,
            destination.as_ptr(), libc::RENAME_NOREPLACE)
    } != 0 {
        return Err(std::io::Error::last_os_error()).context("Не удалось опубликовать транзакцию");
    }
    fs::File::open(parent)?.sync_all()?;
    let current = fs::symlink_metadata(installed)?;
    ensure!(current.dev() == guarded.dev() && current.ino() == guarded.ino(),
        "Установленная программа изменилась");
    fs::rename(published.join("candidate"), installed)?;
    fs::File::open(parent)?.sync_all()?;
    fs::File::open(&published)?.sync_all()?;
    Ok(published.join("previous"))
}

fn file_sha256(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut file = fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

#[derive(Debug, PartialEq, Eq)]
enum PendingPhase {
    Prepared,
    Replaced,
    Restoring,
    Restored,
}

struct RecoveryLease(Option<fs::File>);
impl RecoveryLease {
    fn into_file(mut self) -> fs::File {
        self.0.take().expect("lease is present")
    }
}
impl Drop for RecoveryLease {
    fn drop(&mut self) {
        if let Some(file) = &self.0 {
            let _ = file.unlock();
        }
    }
}

fn lock_installation(installed: &Path) -> Result<(RecoveryLease, Option<fs::File>)> {
    use std::os::unix::fs::OpenOptionsExt;
    let parent = installed.parent().context("Нет каталога установки")?;
    let directory = if parent.file_name().is_some_and(|name| name == "videodock")
        && parent.parent().is_some_and(|path| path.ends_with(".local/lib"))
    {
        let path = parent.parent().context("Нет родительского каталога установки")?;
        let directory = fs::OpenOptions::new().read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
            .open(path)?;
        let info = directory.metadata()?;
        ensure!(
            path.is_absolute() && path.canonicalize()? == path && info.is_dir()
                && info.uid() == unsafe { libc::geteuid() } && info.mode() & 0o022 == 0,
            "Небезопасный родительский каталог установки"
        );
        directory.try_lock().context("Установка занята установщиком")?;
        Some(directory)
    } else {
        None
    };
    let info = fs::symlink_metadata(parent)?;
    ensure!(
        installed.is_absolute() && parent.canonicalize()? == parent && info.is_dir()
            && info.uid() == unsafe { libc::geteuid() } && info.mode() & 0o022 == 0,
        "Небезопасный каталог установки"
    );
    let lock = fs::OpenOptions::new()
        .read(true).write(true).create(true).truncate(false)
        .mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(parent.join(".videodock-update.lock"))?;
    let info = lock.metadata()?;
    ensure!(
        info.is_file() && info.uid() == unsafe { libc::geteuid() }
            && info.nlink() == 1 && info.mode() & 0o777 == 0o600,
        "Небезопасная блокировка установки"
    );
    lock.try_lock().context("Установка занята другим обновлением")?;
    Ok((RecoveryLease(Some(lock)), directory))
}

fn read_transaction(stage: &Path, installed: &Path, profile: &Path) -> Result<Transaction> {
    let owner = unsafe { libc::geteuid() };
    let parent = installed.parent().context("Нет каталога установки")?;
    let stage_info = fs::symlink_metadata(stage)?;
    let parent_info = fs::symlink_metadata(parent)?;
    let profile_info = fs::symlink_metadata(profile)?;
    ensure!(
        installed.is_absolute()
            && stage.parent() == Some(parent)
            && stage.canonicalize()? == stage
            && stage.file_name().is_some_and(|name| name.as_encoded_bytes().starts_with(b".videodock-update-"))
            && stage_info.is_dir() && !stage_info.file_type().is_symlink()
            && stage_info.uid() == owner && stage_info.mode() & 0o777 == 0o700
            && parent.canonicalize()? == parent && parent_info.is_dir()
            && parent_info.uid() == owner && parent_info.mode() & 0o022 == 0
            && profile.is_absolute() && profile.canonicalize()? == profile
            && profile_info.is_dir() && !profile_info.file_type().is_symlink()
            && profile_info.uid() == owner && profile_info.mode() & 0o022 == 0,
        "Небезопасные пути транзакции"
    );
    let journal = stage.join("transaction.json");
    let info = fs::symlink_metadata(&journal)?;
    ensure!(
        info.is_file() && !info.file_type().is_symlink() && info.uid() == owner
            && info.nlink() == 1 && info.mode() & 0o777 == 0o600 && info.len() <= 65536,
        "Небезопасный журнал транзакции"
    );
    let transaction: Transaction = serde_json::from_slice(&fs::read(journal)?)?;
    ensure!(
        transaction.installed == installed && transaction.profile == profile
            && [&transaction.previous_sha256, &transaction.candidate_sha256, &transaction.archive_sha256]
                .into_iter()
                .all(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))),
        "Журнал относится к другой транзакции"
    );
    Ok(transaction)
}

fn find_pending_transaction(installed: &Path, profile: &Path) -> Result<Option<PathBuf>> {
    let parent = installed.parent().context("Нет каталога установки")?;
    ensure!(
        installed.is_absolute() && parent.canonicalize()? == parent
            && profile.is_absolute() && profile.canonicalize()? == profile,
        "Небезопасные пути установки или профиля"
    );
    let mut pending = None;
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        if !entry.file_name().as_encoded_bytes().starts_with(b".videodock-update-") {
            continue;
        }
        let stage = entry.path();
        read_transaction(&stage, installed, profile)?;
        let hash = file_sha256(&stage.join("transaction.json"))?;
        let mut completed = false;
        let mut needs_detach = false;
        for name in ["committed", "rolled-back"] {
            match fs::symlink_metadata(stage.join(name)) {
                Ok(info) => {
                    ensure!(
                        !completed && info.is_file() && !info.file_type().is_symlink()
                            && info.uid() == unsafe { libc::geteuid() } && info.nlink() == 1
                            && info.mode() & 0o777 == 0o600 && info.len() == 64
                            && fs::read_to_string(stage.join(name))? == hash,
                        "Неверное подтверждение транзакции"
                    );
                    completed = true;
                    if name == "rolled-back" {
                        let previous = fs::symlink_metadata(stage.join("previous"))?;
                        let current = fs::symlink_metadata(installed)?;
                        needs_detach = previous.dev() == current.dev() && previous.ino() == current.ino();
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        if !completed || needs_detach {
            ensure!(pending.is_none(), "Найдено несколько незавершённых транзакций");
            pending = Some(stage);
        }
    }
    if let Some(stage) = &pending {
        validate_pending_transaction(stage, installed, profile)?;
    }
    Ok(pending)
}

fn rollback_marker_valid(stage: &Path) -> Result<bool> {
    let marker = stage.join("rolled-back");
    match fs::symlink_metadata(&marker) {
        Ok(info) => {
            ensure!(
                info.is_file() && !info.file_type().is_symlink()
                    && info.uid() == unsafe { libc::geteuid() } && info.nlink() == 1
                    && info.mode() & 0o777 == 0o600 && info.len() == 64
                    && fs::read_to_string(marker)? == file_sha256(&stage.join("transaction.json"))?,
                "Неверное подтверждение восстановления"
            );
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn validate_pending_transaction(stage: &Path, installed: &Path, profile: &Path) -> Result<PendingPhase> {
    let owner = unsafe { libc::geteuid() };
    let transaction = read_transaction(stage, installed, profile)?;
    match fs::symlink_metadata(stage.join("committed")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
        Ok(_) => anyhow::bail!("Транзакция уже завершена"),
    }
    let candidate = stage.join("candidate");
    let candidate_exists = match fs::symlink_metadata(&candidate) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    let backup = stage.join("previous");
    let previous = fs::symlink_metadata(&backup)?;
    let current = fs::symlink_metadata(installed)?;
    let restore = stage.join("restore-binary");
    let restore_info = match fs::symlink_metadata(&restore) {
        Ok(info) => Some(info),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let same_inode = previous.dev() == current.dev() && previous.ino() == current.ino();
    let phase = if candidate_exists {
        ensure!(restore_info.is_none(), "Неоднозначная фаза восстановления");
        PendingPhase::Prepared
    } else if same_inode
        || (restore_info.is_none() && rollback_marker_valid(stage)?
            && current.nlink() == 1 && previous.nlink() == 1
            && file_sha256(installed)? == transaction.previous_sha256)
    {
        ensure!(restore_info.is_none(), "Неоднозначная фаза восстановления");
        PendingPhase::Restored
    } else if let Some(info) = &restore_info {
        ensure!(
            info.is_file() && !info.file_type().is_symlink()
                && info.uid() == owner && info.dev() == previous.dev()
                && info.ino() == previous.ino() && info.nlink() == 2,
            "Небезопасная временная копия восстановления"
        );
        PendingPhase::Restoring
    } else {
        PendingPhase::Replaced
    };
    let (new_binary, links) = match phase {
        PendingPhase::Prepared => {
            ensure!(
                (same_inode && current.nlink() == 2)
                    || (!same_inode && current.nlink() == 1 && previous.nlink() == 1),
                "Предыдущая программа не совпадает с резервной копией"
            );
            (Some(candidate), if same_inode { 2 } else { 1 })
        }
        PendingPhase::Replaced => (Some(installed.to_owned()), 1),
        PendingPhase::Restoring => (Some(installed.to_owned()), 2),
        PendingPhase::Restored => {
            ensure!(
                (same_inode && current.nlink() == 2) || (!same_inode && current.nlink() == 1),
                "Неоднозначная резервная копия"
            );
            (None, if same_inode { 2 } else { 1 })
        }
    };
    let mut files = vec![(backup, &transaction.previous_sha256, links)];
    if matches!(phase, PendingPhase::Prepared | PendingPhase::Restored) && !same_inode {
        files.push((installed.to_owned(), &transaction.previous_sha256, 1));
    }
    if let Some(new_binary) = new_binary {
        files.push((new_binary, &transaction.candidate_sha256, 1));
    }
    for (path, expected, link_count) in files {
        let info = fs::symlink_metadata(&path)?;
        ensure!(
            info.is_file() && !info.file_type().is_symlink()
                && info.uid() == owner && info.nlink() == link_count && info.len() <= 512 * 1024 * 1024
                && file_sha256(&path)? == *expected,
            "Файл транзакции изменён или небезопасен"
        );
    }
    Ok(phase)
}

fn detach_restored_backup(stage: &Path, installed: &Path) -> Result<()> {
    let backup = stage.join("previous");
    let previous = fs::symlink_metadata(&backup)?;
    let current = fs::symlink_metadata(installed)?;
    if previous.dev() != current.dev() || previous.ino() != current.ino() {
        return Ok(());
    }
    let copy = tempfile::NamedTempFile::new_in(stage)?;
    fs::copy(&backup, copy.path())?;
    copy.as_file().sync_all()?;
    ensure!(file_sha256(copy.path())? == file_sha256(&backup)?, "Резервная копия изменилась");
    copy.persist(&backup).map_err(|error| error.error)?;
    fs::File::open(stage)?.sync_all()?;
    Ok(())
}

pub fn recover_pending_transaction(stage: &Path, installed: &Path, profile: &Path) -> Result<()> {
    let _installation = lock_installation(installed)?;
    validate_pending_transaction(stage, installed, profile)?;
    let _lease = RecoveryLease(Some(crate::engine::lock_profile(profile)
        .context("Профиль занят; восстановление отложено")?));
    recover_pending_locked(stage, installed, profile)
}

pub fn recover_discovered_transaction(installed: &Path, profile: &Path) -> Result<()> {
    let _installation = lock_installation(installed)?;
    recover_discovered_locked(installed, profile)
}

pub fn export_previous_recovery(stage: &Path, installed: &Path, profile: &Path, destination: &Path, current: bool) -> Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let _installation = lock_installation(installed)?;
    validate_pending_transaction(stage, installed, profile)?;
    let _profile = RecoveryLease(Some(crate::engine::lock_profile(profile)
        .context("Профиль занят; экспорт отложен")?));
    let parent = destination.parent().context("Нет родительского каталога экспорта")?;
    let info = fs::symlink_metadata(parent)?;
    ensure!(
        destination.is_absolute() && destination.file_name().is_some()
            && parent.canonicalize()? == parent && info.is_dir()
            && info.uid() == unsafe { libc::geteuid() } && info.mode() & 0o022 == 0
            && !destination.starts_with(profile) && !destination.starts_with(stage),
        "Небезопасный путь экспорта"
    );
    let journal_hash = file_sha256(&stage.join("transaction.json"))?;
    let previous = read_transaction(stage, installed, profile)?.previous_sha256;
    let snapshot = if current { preserve_changed_profile(stage, profile)? } else { stage.to_owned() };
    let export_id = if current {
        format!("{journal_hash}{}", file_sha256(&snapshot.join("profile-manifest.json"))?)
    } else {
        journal_hash
    };
    match fs::symlink_metadata(destination) {
        Ok(info) => {
            let marker = destination.join(".videodock-export");
            let marker_info = fs::symlink_metadata(&marker)?;
            let binary = destination.join("videodock");
            let binary_info = fs::symlink_metadata(&binary)?;
            let exported_profile = destination.join("profile");
            let profile_info = fs::symlink_metadata(&exported_profile)?;
            let original_info = fs::symlink_metadata(stage.join("previous"))?;
            let owner = unsafe { libc::geteuid() };
            ensure!(
                info.is_dir() && !info.file_type().is_symlink() && info.uid() == owner
                    && info.mode() & 0o777 == 0o700 && destination.canonicalize()? == destination
                    && marker_info.is_file() && !marker_info.file_type().is_symlink()
                    && marker_info.uid() == owner && marker_info.nlink() == 1
                    && marker_info.mode() & 0o777 == 0o600 && marker_info.len() == export_id.len() as u64
                    && fs::read_to_string(marker)? == export_id
                    && binary_info.is_file() && !binary_info.file_type().is_symlink()
                    && binary_info.uid() == owner && binary_info.nlink() == 1
                    && binary_info.mode() & 0o7777 == original_info.mode() & 0o7777
                    && file_sha256(&binary)? == previous
                    && profile_info.is_dir() && !profile_info.file_type().is_symlink()
                    && profile_info.uid() == owner && exported_profile.canonicalize()? == exported_profile,
                "Существующий экспорт изменён или небезопасен"
            );
            ensure!(super::macos::profile_matches_snapshot(&snapshot, &exported_profile)?,
                "Существующий профиль экспорта изменён");
            fs::File::open(parent)?.sync_all()?;
            return Ok(());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let temporary = tempfile::Builder::new().prefix(".videodock-export-").tempdir_in(parent)?;
    fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700))?;
    let binary = temporary.path().join("videodock");
    fs::copy(stage.join("previous"), &binary)?;
    fs::File::open(&binary)?.sync_all()?;
    ensure!(file_sha256(&binary)? == previous,
        "Копия программы повреждена");
    super::macos::export_profile_snapshot(&snapshot, &temporary.path().join("profile"))?;
    ensure!(super::macos::profile_matches_snapshot(&snapshot, &temporary.path().join("profile"))?,
        "Копия профиля повреждена");
    let mut marker = fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
        .open(temporary.path().join(".videodock-export"))?;
    write!(marker, "{export_id}")?;
    marker.sync_all()?;
    fs::File::open(temporary.path())?.sync_all()?;
    use std::os::unix::ffi::OsStrExt;
    let source = std::ffi::CString::new(temporary.path().as_os_str().as_bytes())?;
    let target = std::ffi::CString::new(destination.as_os_str().as_bytes())?;
    if unsafe {
        libc::renameat2(libc::AT_FDCWD, source.as_ptr(), libc::AT_FDCWD,
            target.as_ptr(), libc::RENAME_NOREPLACE)
    } != 0 {
        return Err(std::io::Error::last_os_error()).context("Не удалось опубликовать экспорт");
    }
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

fn recover_discovered_locked(installed: &Path, profile: &Path) -> Result<()> {
    let info = fs::symlink_metadata(profile)?;
    ensure!(
        profile.is_absolute() && profile.canonicalize()? == profile && info.is_dir()
            && !info.file_type().is_symlink() && info.uid() == unsafe { libc::geteuid() }
            && info.mode() & 0o022 == 0,
        "Небезопасный профиль"
    );
    let _lease = RecoveryLease(Some(crate::engine::lock_profile(profile)
        .context("Профиль занят; восстановление отложено")?));
    if let Some(stage) = find_pending_transaction(installed, profile)? {
        recover_pending_locked(&stage, installed, profile)?;
    }
    Ok(())
}

fn prepare_missing_profile(installed: &Path, profile: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    match fs::symlink_metadata(profile) {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    ensure!(
        profile.is_absolute()
            && profile.file_name().is_some()
            && !profile.components().any(|part| matches!(part, std::path::Component::ParentDir))
            && !profile.to_string_lossy().to_lowercase().contains("dropbox")
            && Some(profile.as_os_str()) != std::env::var_os("HOME").as_deref()
            && profile != std::env::temp_dir(),
        "Небезопасный путь нового профиля"
    );
    let parent = installed.parent().context("Нет каталога установки")?;
    for entry in fs::read_dir(parent)? {
        ensure!(
            !entry?.file_name().as_encoded_bytes().starts_with(b".videodock-update-"),
            "Профиль отсутствует при наличии транзакции обновления"
        );
    }
    let mut ancestor = profile.parent().context("Нет родительского каталога профиля")?;
    loop {
        match fs::symlink_metadata(ancestor) {
            Ok(info) => {
                ensure!(
                    info.is_dir() && !info.file_type().is_symlink()
                        && info.uid() == unsafe { libc::geteuid() }
                        && info.mode() & 0o022 == 0
                        && ancestor.canonicalize()? == ancestor,
                    "Небезопасный родительский каталог профиля"
                );
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                ancestor = ancestor.parent().context("Нет безопасного родительского каталога")?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    fs::DirBuilder::new().recursive(true).mode(0o700).create(profile)?;
    Ok(())
}

/// Experimental launcher; not yet connected to the installed application.
// shortcut: older binaries may close the inherited lock, so gate migration before integration.
pub fn launch_with_recovery(installed: &Path, profile: &Path) -> Result<()> {
    use std::{io::ErrorKind, os::{fd::AsRawFd, unix::{net::UnixStream, process::CommandExt}}, time::{Duration, Instant}};

    let manual_install = || -> Result<Option<PathBuf>> {
        let Some(directory) = installed.parent() else { return Ok(None) };
        let Some(parent) = directory.parent() else { return Ok(None) };
        if installed.file_name().is_none_or(|name| name != "videodock")
            || directory.file_name().is_none_or(|name| name != "videodock")
            || !parent.ends_with(".local/lib")
        {
            return Ok(None);
        }
        let mut pending = None;
        for entry in fs::read_dir(parent)? {
            let entry = entry?;
            if entry.file_name().as_bytes().starts_with(b".videodock-install.") {
                ensure!(pending.is_none(), "Несколько незавершённых установок");
                pending = Some(entry.path());
            }
        }
        Ok(pending)
    };
    if let Some(stage) = manual_install()? {
        let installed_dir = installed.parent().context("Нет каталога установки")?;
        let lib = installed_dir.parent().context("Нет родительского каталога установки")?;
        let directory = fs::File::open(lib)?;
        directory.try_lock().context("Установка занята другим процессом")?;
        let (_, identity) = inspect_install_locked(&stage, installed_dir, b".videodock-install.")?;
        if let Some(digest) = &identity.recovery_sha256 {
            if file_sha256(Path::new("/proc/self/exe"))? != *digest {
                let version = journal_recovery_dir(lib, digest)?;
                verify_journal_recovery_marker(&version)?;
                let helper = journal_recovery_snapshot(lib, digest)?;
                drop(directory);
                let error = std::process::Command::new(format!("/proc/self/fd/{}", helper.as_raw_fd()))
                    .arg("--launch").arg(installed).arg(profile).exec();
                return Err(error.into());
            }
        }
        drop(directory);
        match fs::symlink_metadata(stage.join("committed")) {
            Ok(_) => finish_confirmed_install(&stage, installed.parent().unwrap(), profile)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound =>
                restore_interrupted_install_inner(&stage, installed.parent().unwrap(), profile, true)?,
            Err(error) => return Err(error.into()),
        }
    }
    let (installation, directory) = lock_installation(installed)?;
    ensure!(manual_install()?.is_none(), "Обнаружена незавершённая установка");
    let installation = installation.into_file();
    prepare_missing_profile(installed, profile)?;
    recover_discovered_locked(installed, profile)?;
    let (mut reader, writer) = UnixStream::pair()?;
    let lock_fd = installation.as_raw_fd();
    let ready_fd = writer.as_raw_fd();
    let directory_fd = directory.as_ref().map(AsRawFd::as_raw_fd);
    let mut command = std::process::Command::new(installed);
    command.env("VIDEODOCK_DATA_DIR", profile)
        .env("VIDEODOCK_LAUNCH_LOCK_FD", lock_fd.to_string())
        .env("VIDEODOCK_LAUNCH_READY_FD", ready_fd.to_string());
    if let Some(fd) = directory_fd {
        command.env("VIDEODOCK_LAUNCH_DIRECTORY_FD", fd.to_string());
    } else {
        command.env_remove("VIDEODOCK_LAUNCH_DIRECTORY_FD");
    }
    unsafe {
        command.pre_exec(move || {
            for fd in [Some(lock_fd), Some(ready_fd), directory_fd].into_iter().flatten() {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    drop(writer);
    reader.set_read_timeout(Some(Duration::from_millis(100)))?;
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut signal = [0u8; 1];
    loop {
        match reader.read(&mut signal) {
            Ok(1) if signal[0] == 1 && child.try_wait()?.is_none() => return Ok(()),
            Ok(_) => break,
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
        if child.try_wait()?.is_some() {
            anyhow::bail!("Приложение завершилось до подтверждения профиля");
        }
        if Instant::now() >= deadline {
            break;
        }
    }
    child.wait().context("Не удалось дождаться завершения приложения")?;
    anyhow::bail!("Приложение не подтвердило захват профиля")
}

fn finish_confirmed_install(stage: &Path, installed: &Path, profile: &Path) -> Result<()> {
    let parent = installed.parent().context("Нет родительского каталога установки")?;
    let directory = fs::File::open(parent)?;
    directory.try_lock().context("Установка занята другим процессом")?;
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        ensure!(!entry.file_name().as_bytes().starts_with(b".videodock-install.")
            || entry.path() == stage, "Есть другая незавершённая установка");
    }
    let (phase, identity) = inspect_install_locked(stage, installed, b".videodock-install.")?;
    verify_journal_recovery(&identity)?;
    let info = fs::symlink_metadata(stage.join("committed"))?;
    ensure!(phase == "after-exchange" && profile.is_absolute()
        && profile.canonicalize()? == profile && identity.profile.as_deref() == Some(profile)
        && info.is_file() && !info.file_type().is_symlink()
        && info.uid() == unsafe { libc::geteuid() } && info.nlink() == 1
        && info.mode() & 0o777 == 0o600 && info.len() == 64
        && fs::read_to_string(stage.join("committed"))? == file_sha256(&stage.join("installation.json"))?,
        "Неверное подтверждение установки");
    let _lease = crate::engine::lock_profile(profile)?;
    let open_binary = |path: &Path| fs::OpenOptions::new().write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(path.join("videodock"));
    let _installed_binary = open_binary(installed).context("Установленная версия запущена или недоступна")?;
    let _staged_binary = open_binary(&stage.join("videodock")).context("Сохранённая версия запущена или недоступна")?;
    ensure!(identity.previous_tree_sha256.as_deref() == Some(super::macos::snapshot_digest(&stage.join("videodock"))?.as_str())
        && identity.candidate_tree_sha256.as_deref() == Some(super::macos::snapshot_digest(installed)?.as_str()),
        "Содержимое версии изменено или не подтверждено");
    let suffix = stage.file_name().context("Нет имени транзакции")?.as_bytes()
        .strip_prefix(b".videodock-install.").context("Неверное имя транзакции")?;
    ensure!(!suffix.is_empty(), "Неверное имя транзакции");
    use std::os::unix::ffi::OsStringExt;
    let mut name = b".videodock-backup.".to_vec();
    name.extend_from_slice(suffix);
    let backup = parent.join(OsString::from_vec(name));
    fs::File::open(stage)?.sync_all()?;
    let source = CString::new(stage.as_os_str().as_bytes())?;
    let target = CString::new(backup.as_os_str().as_bytes())?;
    ensure!(unsafe { libc::renameat2(libc::AT_FDCWD, source.as_ptr(), libc::AT_FDCWD,
        target.as_ptr(), libc::RENAME_NOREPLACE) } == 0,
        "Не удалось сохранить прежнюю версию: {}", std::io::Error::last_os_error());
    directory.sync_all()?;
    Ok(())
}

pub struct LaunchHandoff {
    lock: fs::File,
    directory: Option<fs::File>,
    ready: std::os::unix::net::UnixStream,
}

pub fn prepare_launch_handoff() -> Result<Option<LaunchHandoff>> {
    use std::os::{fd::FromRawFd, unix::fs::FileTypeExt};
    let (lock, ready, directory) = match (std::env::var("VIDEODOCK_LAUNCH_LOCK_FD"), std::env::var("VIDEODOCK_LAUNCH_READY_FD"), std::env::var("VIDEODOCK_LAUNCH_DIRECTORY_FD")) {
        (Err(std::env::VarError::NotPresent), Err(std::env::VarError::NotPresent), Err(std::env::VarError::NotPresent)) => return Ok(None),
        (Ok(lock), Ok(ready), directory) => (lock.parse::<i32>()?, ready.parse::<i32>()?,
            match directory {
                Ok(fd) => Some(fd.parse::<i32>()?),
                Err(std::env::VarError::NotPresent) => None,
                Err(error) => return Err(error.into()),
            }),
        _ => anyhow::bail!("Неполная передача запуска"),
    };
    ensure!(lock >= 3 && ready >= 3 && lock != ready
        && directory.is_none_or(|fd| fd >= 3 && fd != lock && fd != ready),
        "Неверные дескрипторы запуска");
    for fd in [Some(lock), Some(ready), directory].into_iter().flatten() {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        ensure!(flags >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } == 0,
            "Неверный дескриптор запуска");
    }
    let lock = unsafe { fs::File::from_raw_fd(lock) };
    let ready = unsafe { std::os::unix::net::UnixStream::from_raw_fd(ready) };
    let directory = directory.map(|fd| unsafe { fs::File::from_raw_fd(fd) });
    ensure!(lock.metadata()?.is_file() && ready.peer_addr().is_ok()
        && directory.as_ref().map(|file| file.metadata().map(|info| info.is_dir())).transpose()?.unwrap_or(true)
        && fs::metadata(format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&ready)))?.file_type().is_socket(),
        "Неверные дескрипторы запуска");
    Ok(Some(LaunchHandoff { lock, directory, ready }))
}

impl LaunchHandoff {
    pub fn profile_locked(self) -> Option<fs::File> {
        use std::os::fd::AsRawFd;
        let _ = unsafe { libc::send(self.ready.as_raw_fd(), [1u8].as_ptr().cast(), 1, libc::MSG_NOSIGNAL) };
        drop(self.lock);
        self.directory
    }
}

pub fn prepare_update_installation_lease() -> Result<Option<fs::File>> {
    use std::os::fd::FromRawFd;
    let fd = match std::env::var("VIDEODOCK_UPDATE_DIRECTORY_FD") {
        Err(std::env::VarError::NotPresent) => return Ok(None),
        Ok(value) => value.parse::<i32>()?,
        Err(error) => return Err(error.into()),
    };
    ensure!(fd >= 3 && std::env::var_os("VIDEODOCK_UPDATE_STAGE").is_some()
        && ["VIDEODOCK_LAUNCH_LOCK_FD", "VIDEODOCK_LAUNCH_READY_FD", "VIDEODOCK_LAUNCH_DIRECTORY_FD"]
            .iter().all(|name| std::env::var_os(name).is_none()),
        "Неверная передача блокировки обновления");
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    ensure!(flags >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } == 0,
        "Неверный дескриптор блокировки обновления");
    let directory = unsafe { fs::File::from_raw_fd(fd) };
    let info = directory.metadata()?;
    let executable = std::env::current_exe()?.canonicalize()?;
    let parent = executable.parent().and_then(Path::parent).context("Нет каталога установки")?;
    let expected = fs::metadata(parent)?;
    ensure!(info.is_dir() && info.uid() == unsafe { libc::geteuid() }
        && info.dev() == expected.dev() && info.ino() == expected.ino(),
        "Неверный каталог блокировки обновления");
    directory.try_lock().context("Установка занята другим процессом")?;
    Ok(Some(directory))
}

pub fn validate_update_installation_stage(executable: &Path, stage: &Path, directory: &fs::File, profile: &Path) -> Result<()> {
    let installed = executable.parent().context("Нет каталога установки")?;
    let parent = installed.parent().context("Нет родительского каталога установки")?;
    let actual = directory.metadata()?;
    let expected = fs::metadata(parent)?;
    ensure!(executable.file_name().is_some_and(|name| name == "videodock")
        && executable.canonicalize()? == executable && actual.is_dir()
        && actual.dev() == expected.dev() && actual.ino() == expected.ino(),
        "Неверная блокировка установки");
    let (phase, identity) = inspect_install_locked(stage, installed, b".videodock-install.")?;
    ensure!(phase == "after-exchange" && profile.canonicalize()? == profile
        && identity.profile.as_deref() == Some(profile), "Неверная транзакция обновления");
    Ok(())
}

fn preserve_changed_profile(stage: &Path, profile: &Path) -> Result<PathBuf> {
    for entry in fs::read_dir(stage)? {
        let entry = entry?;
        if !entry.file_name().as_encoded_bytes().starts_with(b"preserved-profile-") {
            continue;
        }
        let info = fs::symlink_metadata(entry.path())?;
        ensure!(
            info.is_dir() && !info.file_type().is_symlink()
                && info.uid() == unsafe { libc::geteuid() } && info.mode() & 0o777 == 0o700,
            "Небезопасная копия изменённого профиля"
        );
        if super::macos::profile_matches_snapshot(&entry.path(), profile)? {
            fs::File::open(stage)?.sync_all()?;
            return Ok(entry.path());
        }
    }
    let preparing = tempfile::Builder::new().prefix(".profile-preserving-").tempdir_in(stage)?;
    fs::set_permissions(preparing.path(), fs::Permissions::from_mode(0o700))?;
    super::macos::snapshot_profile(preparing.path(), profile)?;
    ensure!(
        super::macos::profile_matches_snapshot(preparing.path(), profile)?,
        "Профиль изменился во время сохранения копии"
    );
    let destination = stage.join(format!("preserved-profile-{}", uuid::Uuid::new_v4()));
    use std::os::unix::ffi::OsStrExt;
    let source = std::ffi::CString::new(preparing.path().as_os_str().as_bytes())?;
    let target = std::ffi::CString::new(destination.as_os_str().as_bytes())?;
    if unsafe {
        libc::renameat2(libc::AT_FDCWD, source.as_ptr(), libc::AT_FDCWD,
            target.as_ptr(), libc::RENAME_NOREPLACE)
    } != 0 {
        return Err(std::io::Error::last_os_error()).context("Не удалось сохранить изменённый профиль");
    }
    fs::File::open(stage)?.sync_all()?;
    Ok(destination)
}

use super::quarantine_archive;

fn recover_pending_locked(stage: &Path, installed: &Path, profile: &Path) -> Result<()> {
    use std::io::Write;
    let phase = validate_pending_transaction(stage, installed, profile)?;
    let marker = stage.join("rolled-back");
    let journal_hash = file_sha256(&stage.join("transaction.json"))?;
    if phase == PendingPhase::Restored {
        fs::File::open(installed.parent().context("Нет каталога установки")?)?.sync_all()?;
    }
    match fs::symlink_metadata(&marker) {
        Ok(info) => {
            ensure!(
                matches!(phase, PendingPhase::Prepared | PendingPhase::Restored)
                    && info.is_file() && !info.file_type().is_symlink()
                    && info.uid() == unsafe { libc::geteuid() } && info.nlink() == 1
                    && info.mode() & 0o777 == 0o600 && info.len() == 64
                    && fs::read_to_string(&marker)? == journal_hash,
                "Неверное подтверждение восстановления"
            );
            fs::File::open(stage)?.sync_all()?;
            detach_restored_backup(stage, installed)?;
            return Ok(());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if matches!(phase, PendingPhase::Replaced | PendingPhase::Restoring) {
        if !super::macos::profile_matches_snapshot(stage, profile)? {
            let preserved = preserve_changed_profile(stage, profile)?;
            anyhow::bail!(
                "Профиль изменился; автоматический откат остановлен, копия сохранена в {}",
                preserved.display()
            );
        }
        let restore = stage.join("restore-binary");
        if phase == PendingPhase::Replaced {
            fs::hard_link(stage.join("previous"), &restore)?;
            fs::File::open(stage)?.sync_all()?;
        }
        fs::rename(&restore, installed)?;
        fs::File::open(installed.parent().context("Нет каталога установки")?)?.sync_all()?;
    }
    let transaction = read_transaction(stage, installed, profile)?;
    quarantine_archive(profile, &transaction.archive_sha256)
        .context("Откат не завершён: не удалось запретить повторную установку пакета")?;
    let mut result = tempfile::NamedTempFile::new_in(stage)?;
    write!(result, "{journal_hash}")?;
    result.as_file().sync_all()?;
    result.persist_noclobber(marker).map_err(|error| error.error)?;
    fs::File::open(stage)?.sync_all()?;
    detach_restored_backup(stage, installed)?;
    Ok(())
}

fn wait_for_startup(
    child: &mut std::process::Child,
    marker: &Path,
    timeout: std::time::Duration,
) -> Result<()> {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + timeout;
    let mut ready_since = None;
    loop {
        ensure!(
            child.try_wait()?.is_none(),
            "Обновлённое приложение завершилось при запуске"
        );
        match fs::symlink_metadata(marker) {
            Ok(info) => {
                ensure!(
                    info.is_file()
                        && info.uid() == unsafe { libc::geteuid() }
                        && info.len() <= 20
                        && fs::read_to_string(marker)? == child.id().to_string(),
                    "Неверное подтверждение запуска"
                );
                let since = *ready_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_secs(2) {
                    return Ok(());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        ensure!(
            Instant::now() < deadline,
            "Нет подтверждения запуска интерфейса"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn replace_pair_and_start(
    archive: &Path,
    update: &Update,
    installed: &Path,
    profile: &Path,
    timeout: std::time::Duration,
) -> Result<()> {
    use std::os::{fd::AsRawFd, unix::process::CommandExt};
    let profile = profile.canonicalize()?;
    let installation = lock_installation(installed)?;
    let directory = installation.1.as_ref().context("Нет блокировки каталога установки")?;
    let lease = crate::engine::lock_profile(&profile)?;
    let installed_dir = installed.parent().context("Нет каталога установки")?;
    let (stage, mut guards) = prepare_update_transaction(
        archive, update, installed_dir, &profile, directory, &lease,
    )?;
    let left = CString::new(installed_dir.as_os_str().as_bytes())?;
    let right = CString::new(stage.join("videodock").as_os_str().as_bytes())?;
    ensure!(unsafe { libc::renameat2(libc::AT_FDCWD, left.as_ptr(), libc::AT_FDCWD,
        right.as_ptr(), libc::RENAME_EXCHANGE) } == 0,
        "Не удалось переключить версии: {}", std::io::Error::last_os_error());
    fs::File::open(&stage)?.sync_all()?;
    directory.sync_all()?;
    drop(guards.pop().context("Нет защиты новой версии")?);
    drop(lease);
    let fd = directory.as_raw_fd();
    let mut command = std::process::Command::new(installed);
    command.env("VIDEODOCK_DATA_DIR", &profile)
        .env("VIDEODOCK_UPDATE_STAGE", &stage)
        .env("VIDEODOCK_UPDATE_DIRECTORY_FD", fd.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    unsafe {
        command.pre_exec(move || {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = None;
    let startup = (|| -> Result<()> {
        child = Some(command.spawn()?);
        wait_for_startup(child.as_mut().unwrap(), &stage.join("ready"), timeout)
    })();
    if let Err(error) = startup {
        if let Some(child) = child.as_mut() {
            let _ = child.kill();
            child.wait().context("Не удалось остановить новую версию")?;
        }
        // Keep rollback available even when the rejection marker cannot be written.
        let rejected = quarantine_archive(&profile, &update.sha256);
        drop(guards);
        drop(installation);
        restore_interrupted_install(&stage, installed_dir, &profile)
            .context("Автоматический откат не завершён; журнал и версии сохранены")?;
        rejected.context("Прежняя версия восстановлена, но не удалось исключить повторную установку пакета")?;
        return Err(error.context("Обновление отменено; прежняя программа и профиль восстановлены"));
    }
    let (phase, identity) = inspect_install_locked(&stage, installed_dir, b".videodock-install.")?;
    ensure!(phase == "after-exchange"
        && identity.previous_tree_sha256.as_deref() == Some(super::macos::snapshot_digest(&stage.join("videodock"))?.as_str())
        && identity.candidate_tree_sha256.as_deref() == Some(super::macos::snapshot_digest(installed_dir)?.as_str()),
        "Содержимое обновления изменилось; журнал сохранён");
    use std::io::Write;
    let mut committed = tempfile::NamedTempFile::new_in(&stage)?;
    write!(committed, "{}", file_sha256(&stage.join("installation.json"))?)?;
    committed.as_file().sync_all()?;
    committed.persist_noclobber(stage.join("committed")).map_err(|error| error.error)?;
    fs::File::open(&stage)?.sync_all()?;
    let suffix = stage.file_name().context("Нет имени транзакции")?.as_bytes()
        .strip_prefix(b".videodock-install.").context("Неверное имя транзакции")?;
    let mut name = b".videodock-backup.".to_vec();
    name.extend_from_slice(suffix);
    use std::os::unix::ffi::OsStringExt;
    let backup = installed_dir.parent().context("Нет родительского каталога")?
        .join(OsString::from_vec(name));
    let source = CString::new(stage.as_os_str().as_bytes())?;
    let target = CString::new(backup.as_os_str().as_bytes())?;
    ensure!(unsafe { libc::renameat2(libc::AT_FDCWD, source.as_ptr(), libc::AT_FDCWD,
        target.as_ptr(), libc::RENAME_NOREPLACE) } == 0,
        "Не удалось сохранить прежнюю версию: {}", std::io::Error::last_os_error());
    directory.sync_all()?;
    Ok(())
}

fn replace_and_start(
    archive: &Path,
    update: &Update,
    installed: &Path,
    profile: &Path,
    timeout: std::time::Duration,
) -> Result<()> {
    use std::os::{fd::AsRawFd, unix::process::CommandExt};
    let profile = profile.canonicalize()?;
    let _installation = lock_installation(installed)?;
    let directory_fd = _installation.1.as_ref().map(AsRawFd::as_raw_fd);
    let lease = crate::engine::lock_profile(&profile)?;
    let backup = replace_binary(archive, update, installed, &profile)?;
    drop(lease);
    let stage = backup.parent().context("Нет каталога восстановления")?;
    let mut child = None;
    let startup = (|| -> Result<()> {
        let mut command = std::process::Command::new(installed);
        command.env("VIDEODOCK_DATA_DIR", &profile)
            .env("VIDEODOCK_UPDATE_STAGE", stage)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Some(fd) = directory_fd {
            command.env("VIDEODOCK_UPDATE_DIRECTORY_FD", fd.to_string());
            unsafe {
                command.pre_exec(move || {
                    let flags = libc::fcntl(fd, libc::F_GETFD);
                    if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        } else {
            command.env_remove("VIDEODOCK_UPDATE_DIRECTORY_FD");
        }
        child = Some(command.spawn()?);
        wait_for_startup(child.as_mut().unwrap(), &stage.join("ready"), timeout)
    })();
    if let Err(error) = startup {
        if let Some(child) = child.as_mut() {
            let _ = child.kill();
            child.wait().context("Не удалось остановить новую версию")?;
        }
        let _lease = crate::engine::lock_profile(&profile)
            .context("Профиль занят; программа и резервная копия не изменены")?;
        recover_pending_locked(stage, installed, &profile)?;
        return Err(error.context("Обновление отменено; прежняя программа и профиль восстановлены"));
    }
    ensure!(
        validate_pending_transaction(stage, installed, &profile)
            .context("Не удалось подтвердить состав обновления после запуска")? == PendingPhase::Replaced,
        "Обновление ещё не установлено"
    );
    use std::io::Write;
    let mut committed = tempfile::NamedTempFile::new_in(stage)?;
    write!(committed, "{}", file_sha256(&stage.join("transaction.json"))?)?;
    committed.as_file().sync_all()?;
    committed.persist_noclobber(stage.join("committed"))
        .map_err(|error| error.error)?;
    fs::File::open(stage)?.sync_all()?;
    Ok(())
}

pub fn extract_update_installation(archive: &Path, update: &Update, stage: &Path) -> Result<()> {
    use std::{collections::BTreeSet, io::Write, path::Component};
    const ROOT: &str = "VideoDock-linux-arch-x86_64";
    const MAX_UNPACKED: u64 = 1024 * 1024 * 1024;
    const MAX_FILE: u64 = 128 * 1024 * 1024;
    let info = fs::symlink_metadata(stage)?;
    ensure!(stage.is_absolute() && stage.canonicalize()? == stage && info.is_dir()
        && info.uid() == unsafe { libc::geteuid() } && info.mode() & 0o777 == 0o700,
        "Небезопасный каталог подготовки");
    let destination = stage.join("videodock");
    ensure!(!destination.exists() && fs::symlink_metadata(&destination).is_err(),
        "Каталог кандидата уже существует");
    super::verify_file(archive, update)?;
    let temporary = tempfile::Builder::new().prefix(".candidate.").tempdir_in(stage)?;
    fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700))?;
    let stream = flate2::read::GzDecoder::new(fs::File::open(archive)?).take(MAX_UNPACKED + 1);
    let mut bundle = tar::Archive::new(stream);
    let mut names = BTreeSet::new();
    let mut directories = BTreeSet::new();
    let mut binaries = [false; 2];
    let mut notices = false;
    let mut license = false;
    let mut count = 0usize;
    for entry in bundle.entries()? {
        let mut entry = entry?;
        count += 1;
        ensure!(count <= 100_000, "Слишком много файлов в архиве");
        let path = entry.path()?.into_owned();
        ensure!(path.components().all(|part| matches!(part, Component::Normal(_))),
            "Небезопасный путь в архиве");
        let relative = path.strip_prefix(ROOT).context("Неожиданный корень архива")?;
        if relative.as_os_str().is_empty() {
            ensure!(entry.header().entry_type().is_dir(), "Неверный корень архива");
            continue;
        }
        let kind = entry.header().entry_type();
        ensure!(kind.is_dir() || kind.is_file(), "Небезопасный тип файла архива");
        if relative == Path::new("assets") || relative == Path::new("assets/videodock.svg")
            || relative == Path::new("install.sh") {
            ensure!(names.insert(relative.to_path_buf()), "Повторяющийся файл архива");
            if relative == Path::new("assets") {
                ensure!(kind.is_dir(), "Неверный каталог архива");
            } else {
                ensure!(kind.is_file() && entry.size() <= MAX_FILE, "Неверный файл архива");
                let size = entry.size();
                ensure!(std::io::copy(&mut entry, &mut std::io::sink())? == size, "Неполный файл");
            }
            continue;
        }
        if relative == Path::new("bin") {
            ensure!(kind.is_dir(), "Неверный каталог программы");
            continue;
        }
        let (target, binary) = if relative == Path::new("bin/videodock") {
            (PathBuf::from("videodock"), Some(0))
        } else if relative == Path::new("bin/videodock-recover") {
            (PathBuf::from("videodock-recover"), Some(1))
        } else if relative.starts_with("licenses")
            || relative == Path::new("THIRD-PARTY-NOTICES.md")
            || relative == Path::new("README.txt") {
            (relative.to_path_buf(), None)
        } else {
            anyhow::bail!("Неожиданный файл архива");
        };
        ensure!(names.insert(target.clone()), "Повторяющийся файл архива");
        let output = temporary.path().join(&target);
        if kind.is_dir() {
            ensure!(binary.is_none() && relative.starts_with("licenses"), "Неверный каталог архива");
            fs::create_dir_all(&output)?;
            directories.insert(output);
            continue;
        }
        let size = entry.size();
        ensure!(size <= MAX_FILE, "Слишком большой файл архива");
        let parent = output.parent().context("Нет каталога файла")?;
        fs::create_dir_all(parent)?;
        let mut directory = parent;
        while directory.starts_with(temporary.path()) {
            directories.insert(directory.to_path_buf());
            if directory == temporary.path() { break; }
            directory = directory.parent().context("Нет родительского каталога")?;
        }
        let mut file = fs::OpenOptions::new().write(true).create_new(true)
            .mode(if binary.is_some() { 0o755 } else { 0o644 })
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(&output)?;
        if let Some(index) = binary {
            ensure!(size >= 64, "Неверный размер программы");
            let mut header = [0; 64];
            entry.read_exact(&mut header)?;
            ensure!(&header[..6] == b"\x7fELF\x02\x01" && header[18..20] == 62u16.to_le_bytes(),
                "Неверный формат программы");
            file.write_all(&header)?;
            ensure!(std::io::copy(&mut entry, &mut file)? == size - 64, "Неполный файл");
            file.set_permissions(fs::Permissions::from_mode(0o755))?;
            binaries[index] = true;
        } else {
            ensure!(std::io::copy(&mut entry, &mut file)? == size, "Неполный файл");
            notices |= relative == Path::new("THIRD-PARTY-NOTICES.md");
            license |= relative.starts_with("licenses");
        }
        file.sync_all()?;
    }
    ensure!(binaries == [true, true] && notices && license, "Неполный пакет обновления");
    let mut stream = bundle.into_inner();
    std::io::copy(&mut stream, &mut std::io::sink())?;
    ensure!(stream.limit() > 0, "Архив слишком велик");
    super::verify_file(archive, update)?;
    for directory in directories.iter().rev() {
        fs::File::open(directory)?.sync_all()?;
    }
    fs::File::open(temporary.path())?.sync_all()?;
    let prepared = temporary.keep();
    let source = CString::new(prepared.as_os_str().as_bytes())?;
    let target = CString::new(destination.as_os_str().as_bytes())?;
    ensure!(unsafe { libc::renameat2(libc::AT_FDCWD, source.as_ptr(), libc::AT_FDCWD,
        target.as_ptr(), libc::RENAME_NOREPLACE) } == 0,
        "Не удалось сохранить подготовленный каталог: {}", std::io::Error::last_os_error());
    fs::File::open(stage)?.sync_all()?;
    Ok(())
}

pub fn publish_prepared_recovery(candidate: &Path, lib: &Path) -> Result<PathBuf> {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::DirBuilderExt;
    let owner = unsafe { libc::geteuid() };
    let stage = candidate.parent().context("Нет каталога подготовки")?;
    ensure!(lib.is_absolute() && lib.ends_with(".local/lib") && lib.canonicalize()? == lib
        && stage.parent() == Some(lib) && stage.canonicalize()? == stage
        && stage.file_name().is_some_and(|name| {
            let name = name.as_bytes();
            name.starts_with(b".videodock-install.") || name.starts_with(b".videodock-preparing-install.")
        })
        && candidate.file_name().is_some_and(|name| name == "videodock")
        && candidate.canonicalize()? == candidate, "Небезопасный путь помощника");
    for (path, private) in [(lib, false), (stage, true), (candidate, false)] {
        let info = fs::symlink_metadata(path)?;
        ensure!(info.is_dir() && info.uid() == owner
            && info.mode() & if private { 0o077 } else { 0o022 } == 0,
            "Небезопасный каталог помощника");
    }
    let source_path = candidate.join("videodock-recover");
    let mut source = fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(&source_path)?;
    let source_info = source.metadata()?;
    ensure!(source_info.is_file() && source_info.uid() == owner && source_info.nlink() == 1
        && source_info.mode() & 0o777 == 0o755 && source_info.len() <= 128 * 1024 * 1024,
        "Небезопасный файл помощника");
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = source.read(&mut buffer)?;
        if count == 0 { break; }
        digest.update(&buffer[..count]);
    }
    let hash = format!("{:x}", digest.finalize());
    source.rewind()?;
    let root = lib.join("videodock-recovery");
    match fs::symlink_metadata(&root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::DirBuilder::new().mode(0o700).create(&root)?;
            fs::File::open(lib)?.sync_all()?;
        }
        Err(error) => return Err(error.into()),
        Ok(_) => {}
    }
    let info = fs::symlink_metadata(&root)?;
    ensure!(info.is_dir() && info.uid() == owner && info.mode() & 0o777 == 0o700
        && root.canonicalize()? == root, "Небезопасный каталог восстановления");
    let version = root.join(&hash);
    let independent = version.join("videodock-recover");
    match fs::symlink_metadata(&version) {
        Ok(info) => {
            let file = fs::symlink_metadata(&independent)?;
            ensure!(info.is_dir() && info.uid() == owner && info.mode() & 0o777 == 0o700
                && version.canonicalize()? == version && file.is_file()
                && !file.file_type().is_symlink() && file.uid() == owner && file.nlink() == 1
                && file.mode() & 0o777 == 0o755 && file.len() == source_info.len()
                && file_sha256(&independent)? == hash, "Конфликт версии помощника");
            return Ok(independent);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let temporary = tempfile::Builder::new().prefix(".preparing.").tempdir_in(&root)?;
    fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700))?;
    let staged = temporary.path().join("videodock-recover");
    let mut output = fs::OpenOptions::new().write(true).create_new(true).mode(0o755)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(&staged)?;
    ensure!(std::io::copy(&mut source.take(128 * 1024 * 1024 + 1), &mut output)? == source_info.len(),
        "Помощник изменился при копировании");
    output.set_permissions(fs::Permissions::from_mode(0o755))?;
    output.sync_all()?;
    ensure!(file_sha256(&staged)? == hash, "Помощник изменился при копировании");
    fs::File::open(temporary.path())?.sync_all()?;
    let staged_dir = temporary.keep();
    let from = CString::new(staged_dir.as_os_str().as_bytes())?;
    let to = CString::new(version.as_os_str().as_bytes())?;
    ensure!(unsafe { libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD,
        to.as_ptr(), libc::RENAME_NOREPLACE) } == 0,
        "Не удалось сохранить независимого помощника: {}", std::io::Error::last_os_error());
    fs::File::open(&root)?.sync_all()?;
    Ok(independent)
}

pub fn prepare_update_transaction(
    archive: &Path, update: &Update, installed: &Path, profile: &Path,
    directory: &fs::File, lease: &fs::File,
) -> Result<(PathBuf, Vec<fs::File>)> {
    use std::os::fd::AsRawFd;
    let lib = installed.parent().context("Нет родительского каталога установки")?;
    let owner = unsafe { libc::geteuid() };
    let lib_info = fs::symlink_metadata(lib)?;
    let installed_info = fs::symlink_metadata(installed)?;
    let profile_info = fs::symlink_metadata(profile)?;
    let lock_info = fs::symlink_metadata(profile.join("state.lock"))?;
    ensure!(lib.is_absolute() && lib.ends_with(".local/lib") && lib.canonicalize()? == lib
        && lib_info.is_dir() && lib_info.uid() == owner && lib_info.mode() & 0o022 == 0
        && installed.file_name().is_some_and(|name| name == "videodock")
        && installed.canonicalize()? == installed && installed_info.is_dir()
        && installed_info.uid() == owner && installed_info.mode() & 0o022 == 0
        && profile.is_absolute() && profile.canonicalize()? == profile
        && !profile.starts_with(installed)
        && profile_info.is_dir() && profile_info.uid() == owner && profile_info.mode() & 0o022 == 0
        && lock_info.is_file() && !lock_info.file_type().is_symlink()
        && lock_info.uid() == owner && lock_info.nlink() == 1,
        "Небезопасные пути установки или профиля");
    for (file, expected) in [(directory, &lib_info), (lease, &lock_info)] {
        let actual = file.metadata()?;
        ensure!(actual.dev() == expected.dev() && actual.ino() == expected.ino()
            && unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
            "Неверная или занятая блокировка");
    }
    for entry in fs::read_dir(lib)? {
        ensure!(!entry?.file_name().as_bytes().starts_with(b".videodock-install."),
            "Обнаружена незавершённая установка");
    }
    for entry in fs::read_dir(installed)? {
        let name = entry?.file_name();
        ensure!(!name.as_bytes().starts_with(b".videodock-update-")
            && !name.as_bytes().starts_with(b".videodock-preparing-"),
            "Сохранены данные предыдущего обновления");
    }
    let stage = tempfile::Builder::new().prefix(".videodock-preparing-install.").tempdir_in(lib)?;
    fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700))?;
    extract_update_installation(archive, update, stage.path())?;
    publish_prepared_recovery(&stage.path().join("videodock"), lib)?;
    let guards = prepare_install_with_locks(stage.path(), installed, profile, directory.as_raw_fd(), lease.as_raw_fd())?;
    let prepared = stage.keep();
    let published = lib.join(format!(".videodock-install.{}", uuid::Uuid::new_v4()));
    let source = CString::new(prepared.as_os_str().as_bytes())?;
    let target = CString::new(published.as_os_str().as_bytes())?;
    ensure!(unsafe { libc::renameat2(libc::AT_FDCWD, source.as_ptr(), libc::AT_FDCWD,
        target.as_ptr(), libc::RENAME_NOREPLACE) } == 0,
        "Не удалось опубликовать подготовленную транзакцию: {}", std::io::Error::last_os_error());
    fs::File::open(lib)?.sync_all()?;
    Ok((published, guards))
}

fn extract_binary(archive: &Path, update: &Update, destination: &Path) -> Result<()> {
    const BINARY: &str = "VideoDock-linux-arch-x86_64/bin/videodock";
    const MAX_BINARY: u64 = 128 * 1024 * 1024;
    const MAX_UNPACKED: u64 = 1024 * 1024 * 1024;
    super::verify_file(archive, update)?;
    let file = fs::File::open(archive)?;
    let stream = flate2::read::GzDecoder::new(file).take(MAX_UNPACKED + 1);
    let mut bundle = tar::Archive::new(stream);
    let parent = destination.parent().context("Нет каталога установки")?;
    let mut candidate = tempfile::NamedTempFile::new_in(parent)?;
    let mut found = false;
    let mut count = 0usize;
    for entry in bundle.entries()? {
        let mut entry = entry?;
        count += 1;
        ensure!(count <= 100_000, "Слишком много файлов в архиве");
        if entry.path()?.as_ref() != Path::new(BINARY) {
            continue;
        }
        ensure!(!found, "В архиве несколько файлов программы");
        ensure!(
            entry.header().entry_type().is_file(),
            "Неверный тип файла программы"
        );
        let size = entry.size();
        ensure!(
            (64..=MAX_BINARY).contains(&size),
            "Неверный размер программы"
        );
        let mut header = [0; 64];
        entry.read_exact(&mut header)?;
        ensure!(
            &header[..6] == b"\x7fELF\x02\x01" && header[18..20] == 62u16.to_le_bytes(),
            "Неверный формат программы"
        );
        use std::io::Write;
        candidate.write_all(&header)?;
        ensure!(
            std::io::copy(&mut entry, &mut candidate)? == size - 64,
            "Неполный файл программы"
        );
        found = true;
    }
    ensure!(found, "В архиве нет программы");
    let mut stream = bundle.into_inner();
    std::io::copy(&mut stream, &mut std::io::sink())?;
    ensure!(stream.limit() > 0, "Архив слишком велик");
    candidate.as_file_mut().seek(SeekFrom::Start(0))?;
    candidate
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o700))?;
    candidate.as_file().sync_all()?;
    candidate
        .persist(destination)
        .map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use sha2::{Digest, Sha256};
    use std::fs;

    fn stage_journal_recovery(lib: &Path) {
        let executable = std::env::current_exe().unwrap();
        let version = lib.join("videodock-recovery").join(file_sha256(&executable).unwrap());
        fs::create_dir_all(&version).unwrap();
        for directory in [version.parent().unwrap(), version.as_path()] {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let copy = version.join("videodock-recover");
        fs::copy(executable, &copy).unwrap();
        fs::set_permissions(copy, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn forked_process_retains_cloexec_write_guard_until_exec_or_exit() {
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("candidate");
        fs::copy("/usr/bin/true", &executable).unwrap();
        let guard = fs::OpenOptions::new().write(true)
            .custom_flags(libc::O_CLOEXEC).open(&executable).unwrap();
        let mut pipe = [0; 2];
        assert_eq!(unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        let child = unsafe { libc::fork() };
        assert!(child >= 0);
        if child == 0 {
            unsafe {
                libc::close(pipe[1]);
                let mut byte = 0u8;
                libc::read(pipe[0], (&mut byte as *mut u8).cast(), 1);
                libc::_exit(0);
            }
        }
        unsafe { libc::close(pipe[0]); }
        assert_ne!(unsafe { libc::fcntl(guard.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC, 0);
        drop(guard);
        let error = std::process::Command::new(&executable).status().unwrap_err();
        unsafe { libc::close(pipe[1]); }
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(child, &mut status, 0) }, child);
        assert_eq!(error.raw_os_error(), Some(libc::ETXTBSY));
        assert!(std::process::Command::new(&executable).status().unwrap().success());
    }

    #[test]
    fn update_transaction_publishes_only_after_pair_and_journal_are_complete() {
        let home = tempfile::tempdir().unwrap();
        let lib = home.path().join(".local/lib");
        let installed = lib.join("videodock");
        let profile = home.path().join("profile");
        fs::create_dir_all(&installed).unwrap();
        for directory in [&lib, &installed] {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::create_dir(&profile).unwrap();
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o700)).unwrap();
        fs::copy("/usr/bin/true", installed.join("videodock")).unwrap();
        fs::write(profile.join("history.txt"), b"history").unwrap();
        let bundle = home.path().join("update.tar.gz");
        let elf = fs::read("/usr/bin/true").unwrap();
        let helper = fs::read("/usr/bin/false").unwrap();
        let update = archive(&bundle, &[
            ("VideoDock-linux-arch-x86_64/bin/videodock", &elf),
            ("VideoDock-linux-arch-x86_64/bin/videodock-recover", &helper),
            ("VideoDock-linux-arch-x86_64/licenses/license.txt", b"license"),
            ("VideoDock-linux-arch-x86_64/THIRD-PARTY-NOTICES.md", b"notices"),
        ]);
        let directory = fs::File::open(&lib).unwrap();
        directory.try_lock().unwrap();
        let lease = crate::engine::lock_profile(&profile).unwrap();
        let mut corrupt = update.clone();
        corrupt.sha256 = "00".repeat(32);
        assert!(prepare_update_transaction(&bundle, &corrupt, &installed, &profile,
            &directory, &lease).is_err());
        assert!(!fs::read_dir(&lib).unwrap().any(|entry| entry.unwrap().file_name().as_bytes()
            .starts_with(b".videodock-install.")));
        assert_eq!(fs::read(installed.join("videodock")).unwrap(), fs::read("/usr/bin/true").unwrap());
        stage_journal_recovery(&lib);
        let (stage, guards) = prepare_update_transaction(&bundle, &update, &installed, &profile,
            &directory, &lease).unwrap();
        assert_eq!(std::process::Command::new(installed.join("videodock")).status().unwrap_err().raw_os_error(),
            Some(libc::ETXTBSY));
        assert_eq!(std::process::Command::new(stage.join("videodock/videodock")).status().unwrap_err().raw_os_error(),
            Some(libc::ETXTBSY));
        assert_eq!(inspect_install_locked(&stage, &installed, b".videodock-install.").unwrap().0,
            "before-exchange");
        assert_eq!(fs::read(stage.join("videodock/videodock")).unwrap(), elf);
        assert_eq!(fs::read(stage.join("videodock/videodock-recover")).unwrap(), helper);
        let hash = format!("{:x}", Sha256::digest(&helper));
        assert_eq!(fs::read(lib.join("videodock-recovery").join(hash).join("videodock-recover")).unwrap(), helper);
        assert_eq!(fs::read(profile.join("history.txt")).unwrap(), b"history");
        let old = CString::new(installed.as_os_str().as_bytes()).unwrap();
        let staged = stage.join("videodock");
        let new = CString::new(staged.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::renameat2(libc::AT_FDCWD, old.as_ptr(), libc::AT_FDCWD,
            new.as_ptr(), libc::RENAME_EXCHANGE) }, 0);
        assert_eq!(std::process::Command::new(installed.join("videodock")).status().unwrap_err().raw_os_error(),
            Some(libc::ETXTBSY));
        assert_eq!(std::process::Command::new(staged.join("videodock")).status().unwrap_err().raw_os_error(),
            Some(libc::ETXTBSY));
        drop(guards);
        assert!(std::process::Command::new(installed.join("videodock")).status().unwrap().success());
        assert!(std::process::Command::new(stage.join("videodock/videodock")).status().unwrap().success());
    }

    #[test]
    #[ignore = "requires strace and ptrace"]
    fn killed_update_preparation_keeps_old_program_launchable_and_retryable() {
        const CHILD: &str = "VIDEODOCK_TEST_PREPARE_ROOT";
        if let Some(root) = std::env::var_os(CHILD) {
            let root = PathBuf::from(root);
            let lib = root.join(".local/lib");
            let installed = lib.join("videodock");
            let profile = root.join("profile");
            let bundle = root.join("update.tar.gz");
            let update = Update { version: "999.0.0".into(), url: String::new(),
                sha256: file_sha256(&bundle).unwrap(), bytes: fs::metadata(&bundle).unwrap().len() };
            let directory = fs::File::open(&lib).unwrap();
            directory.try_lock().unwrap();
            let lease = crate::engine::lock_profile(&profile).unwrap();
            stage_journal_recovery(&lib);
            prepare_update_transaction(&bundle, &update, &installed, &profile, &directory, &lease).unwrap();
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let lib = home.path().join(".local/lib");
        let installed = lib.join("videodock");
        let profile = home.path().join("profile");
        fs::create_dir_all(&installed).unwrap();
        for directory in [&lib, &installed] {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::create_dir(&profile).unwrap();
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o700)).unwrap();
        fs::copy("/usr/bin/true", installed.join("videodock")).unwrap();
        fs::write(profile.join("history.txt"), b"history").unwrap();
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        let bundle = home.path().join("update.tar.gz");
        archive(&bundle, &[
            ("VideoDock-linux-arch-x86_64/bin/videodock", &elf),
            ("VideoDock-linux-arch-x86_64/bin/videodock-recover", &elf),
            ("VideoDock-linux-arch-x86_64/licenses/license.txt", b"license"),
            ("VideoDock-linux-arch-x86_64/THIRD-PARTY-NOTICES.md", b"notices"),
        ]);
        let name = "updater::linux::tests::killed_update_preparation_keeps_old_program_launchable_and_retryable";
        let failed = std::process::Command::new("strace")
            .args(["-f", "-e", "trace=renameat2", "-e", "inject=renameat2:signal=SIGKILL:when=1"])
            .arg(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", name]).env(CHILD, home.path())
            .output().unwrap();
        assert!(!failed.status.success());
        assert!(String::from_utf8_lossy(&failed.stderr).contains("SIGKILL"));
        assert!(std::process::Command::new(installed.join("videodock")).status().unwrap().success());
        assert_eq!(fs::read(profile.join("history.txt")).unwrap(), b"history");
        let names: Vec<_> = fs::read_dir(&lib).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert!(names.iter().any(|name| name.as_bytes().starts_with(b".videodock-preparing-install.")));
        assert!(!names.iter().any(|name| name.as_bytes().starts_with(b".videodock-install.")));
        let retry = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", name]).env(CHILD, home.path()).output().unwrap();
        assert!(retry.status.success(), "{}\n{}", String::from_utf8_lossy(&retry.stdout),
            String::from_utf8_lossy(&retry.stderr));
        let published: Vec<_> = fs::read_dir(&lib).unwrap().map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name().unwrap().as_bytes().starts_with(b".videodock-install."))
            .collect();
        assert_eq!(published.len(), 1);
        assert_eq!(inspect_interrupted_install(&published[0], &installed).unwrap(), "before-exchange");
        assert_eq!(fs::read(profile.join("history.txt")).unwrap(), b"history");
    }

    #[test]
    fn prepared_recovery_is_published_independently_without_overwriting_conflicts() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let lib = home.path().join(".local/lib");
        let candidate = lib.join(".videodock-install.fixture/videodock");
        fs::create_dir_all(&candidate).unwrap();
        fs::set_permissions(&lib, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(candidate.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&candidate, fs::Permissions::from_mode(0o700)).unwrap();
        let source = candidate.join("videodock-recover");
        fs::write(&source, b"new helper").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
        let independent = publish_prepared_recovery(&candidate, &lib).unwrap();
        assert_eq!(fs::read(&independent).unwrap(), b"new helper");
        assert_ne!(fs::metadata(&source).unwrap().ino(), fs::metadata(&independent).unwrap().ino());
        let inode = fs::metadata(&independent).unwrap().ino();
        assert_eq!(publish_prepared_recovery(&candidate, &lib).unwrap(), independent);
        assert_eq!(fs::metadata(&independent).unwrap().ino(), inode);
        fs::write(&independent, b"conflicting helper").unwrap();
        assert!(publish_prepared_recovery(&candidate, &lib).is_err());
        assert_eq!(fs::read(&independent).unwrap(), b"conflicting helper");
        assert_eq!(fs::read(&source).unwrap(), b"new helper");
        fs::remove_file(&independent).unwrap();
        symlink(&source, &independent).unwrap();
        assert!(publish_prepared_recovery(&candidate, &lib).is_err());
        assert_eq!(fs::read(&source).unwrap(), b"new helper");
    }

    #[test]
    fn current_linux_package_prepares_update_installation() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("update.tar.gz");
        let stage = dir.path().join("stage");
        fs::create_dir(&stage).unwrap();
        fs::set_permissions(&stage, fs::Permissions::from_mode(0o700)).unwrap();
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/rust/package-linux.sh");
        assert!(std::process::Command::new("sh").arg(script)
            .args([Path::new("/usr/bin/true"), Path::new("/usr/bin/true"), &bundle])
            .status().unwrap().success());
        let update = Update { version: "999.0.0".into(), url: String::new(),
            sha256: file_sha256(&bundle).unwrap(), bytes: fs::metadata(&bundle).unwrap().len() };
        extract_update_installation(&bundle, &update, &stage).unwrap();
        let candidate = stage.join("videodock");
        assert_eq!(fs::read(candidate.join("videodock")).unwrap(), fs::read("/usr/bin/true").unwrap());
        assert_eq!(fs::read(candidate.join("videodock-recover")).unwrap(), fs::read("/usr/bin/true").unwrap());
        assert!(!candidate.join("install.sh").exists());
        assert!(!candidate.join("assets").exists());
    }

    #[test]
    fn update_package_prepares_complete_pair_and_rejects_incomplete_or_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("update.tar.gz");
        let stage = dir.path().join("stage");
        fs::create_dir(&stage).unwrap();
        fs::set_permissions(&stage, fs::Permissions::from_mode(0o700)).unwrap();
        let binary = "VideoDock-linux-arch-x86_64/bin/videodock";
        let recovery = "VideoDock-linux-arch-x86_64/bin/videodock-recover";
        let license = "VideoDock-linux-arch-x86_64/licenses/example/license.txt";
        let notices = "VideoDock-linux-arch-x86_64/THIRD-PARTY-NOTICES.md";
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        let mut other_elf = elf;
        other_elf[63] = 1;
        let incomplete = archive(&bundle, &[(binary, &elf)]);
        assert!(extract_update_installation(&bundle, &incomplete, &stage).is_err());
        assert!(!stage.join("videodock").exists());
        let duplicate = archive(&bundle, &[(binary, &elf), (recovery, &other_elf), (recovery, &elf)]);
        assert!(extract_update_installation(&bundle, &duplicate, &stage).is_err());
        assert!(!stage.join("videodock").exists());
        let installer = "VideoDock-linux-arch-x86_64/install.sh";
        let duplicate_installer = archive(&bundle, &[(binary, &elf), (recovery, &other_elf),
            (license, b"license"), (notices, b"notices"), (installer, b"one"), (installer, b"two")]);
        assert!(extract_update_installation(&bundle, &duplicate_installer, &stage).is_err());
        let unexpected = archive(&bundle, &[(binary, &elf), (recovery, &other_elf),
            (license, b"license"), (notices, b"notices"),
            ("VideoDock-linux-arch-x86_64/assets/other.svg", b"unexpected")]);
        assert!(extract_update_installation(&bundle, &unexpected, &stage).is_err());
        assert!(!stage.join("videodock").exists());
        let update = archive(&bundle, &[(binary, &elf), (recovery, &other_elf),
            (license, b"license"), (notices, b"notices")]);
        extract_update_installation(&bundle, &update, &stage).unwrap();
        let candidate = stage.join("videodock");
        assert_eq!(fs::read(candidate.join("videodock")).unwrap(), elf);
        assert_eq!(fs::read(candidate.join("videodock-recover")).unwrap(), other_elf);
        assert_eq!(fs::read(candidate.join("licenses/example/license.txt")).unwrap(), b"license");
        assert_eq!(fs::read(candidate.join("THIRD-PARTY-NOTICES.md")).unwrap(), b"notices");
        assert_eq!(fs::metadata(candidate.join("videodock-recover")).unwrap().mode() & 0o777, 0o755);
        assert!(extract_update_installation(&bundle, &update, &stage).is_err());
    }

    #[test]
    fn update_package_rejects_symlink_without_publishing_candidate() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("update.tar.gz");
        let stage = dir.path().join("stage");
        fs::create_dir(&stage).unwrap();
        fs::set_permissions(&stage, fs::Permissions::from_mode(0o700)).unwrap();
        let output = fs::File::create(&bundle).unwrap();
        let mut writer = tar::Builder::new(GzEncoder::new(output, Compression::fast()));
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_link_name("../../outside").unwrap();
        header.set_cksum();
        writer.append_data(&mut header,
            "VideoDock-linux-arch-x86_64/licenses/link", &[][..]).unwrap();
        writer.into_inner().unwrap().finish().unwrap();
        let bytes = fs::read(&bundle).unwrap();
        let update = Update { version: "999.0.0".into(), url: String::new(),
            sha256: format!("{:x}", Sha256::digest(&bytes)), bytes: bytes.len() as u64 };
        let error = extract_update_installation(&bundle, &update, &stage).unwrap_err();
        assert!(error.to_string().contains("тип файла"));
        assert!(!stage.join("videodock").exists());
    }

    #[test]
    fn update_package_rejects_parent_traversal_without_writing_outside_stage() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("update.tar.gz");
        let stage = dir.path().join("stage");
        fs::create_dir(&stage).unwrap();
        fs::set_permissions(&stage, fs::Permissions::from_mode(0o700)).unwrap();
        let output = fs::File::create(&bundle).unwrap();
        let mut writer = tar::Builder::new(GzEncoder::new(output, Compression::fast()));
        let mut header = tar::Header::new_gnu();
        header.set_size(1);
        header.set_mode(0o644);
        let name = b"VideoDock-linux-arch-x86_64/licenses/../../outside";
        header.as_mut_bytes()[..name.len()].copy_from_slice(name);
        header.set_cksum();
        writer.append(&header, &b"x"[..]).unwrap();
        writer.into_inner().unwrap().finish().unwrap();
        let bytes = fs::read(&bundle).unwrap();
        let update = Update { version: "999.0.0".into(), url: String::new(),
            sha256: format!("{:x}", Sha256::digest(&bytes)), bytes: bytes.len() as u64 };
        let error = extract_update_installation(&bundle, &update, &stage).unwrap_err();
        assert!(format!("{error:#}").contains("Небезопасный путь"));
        assert!(!dir.path().join("outside").exists());
        assert!(!stage.join("videodock").exists());
    }

    #[test]
    fn prepared_update_pair_is_restored_together_after_interrupted_exchange() {
        use std::os::fd::AsRawFd;
        let home = tempfile::tempdir().unwrap();
        let parent = home.path().join(".local/lib");
        let installed = parent.join("videodock");
        let profile = home.path().join("profile");
        fs::create_dir_all(&installed).unwrap();
        for directory in [&parent, &installed] {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::create_dir(&profile).unwrap();
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(installed.join("videodock"), b"old desktop").unwrap();
        fs::write(installed.join("videodock-recover"), b"old helper").unwrap();
        fs::write(profile.join("history.txt"), b"history").unwrap();
        let stage = tempfile::Builder::new().prefix(".videodock-install.").tempdir_in(&parent).unwrap();
        fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let bundle = home.path().join("update.tar.gz");
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        let mut helper = elf;
        helper[63] = 1;
        let update = archive(&bundle, &[
            ("VideoDock-linux-arch-x86_64/bin/videodock", &elf),
            ("VideoDock-linux-arch-x86_64/bin/videodock-recover", &helper),
            ("VideoDock-linux-arch-x86_64/licenses/license.txt", b"license"),
            ("VideoDock-linux-arch-x86_64/THIRD-PARTY-NOTICES.md", b"notices"),
        ]);
        extract_update_installation(&bundle, &update, stage.path()).unwrap();
        let candidate = stage.path().join("videodock");
        let independent = publish_prepared_recovery(&candidate, &parent).unwrap();
        assert_eq!(fs::read(&independent).unwrap(), helper);
        let directory = fs::File::open(&parent).unwrap();
        directory.try_lock().unwrap();
        let lease = crate::engine::lock_profile(&profile).unwrap();
        stage_journal_recovery(&parent);
        prepare_install_with_locks(stage.path(), &installed, &profile,
            directory.as_raw_fd(), lease.as_raw_fd()).unwrap();
        let old = CString::new(installed.as_os_str().as_bytes()).unwrap();
        let new = CString::new(candidate.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::renameat2(libc::AT_FDCWD, old.as_ptr(), libc::AT_FDCWD,
            new.as_ptr(), libc::RENAME_EXCHANGE) }, 0);
        assert_eq!(fs::read(installed.join("videodock")).unwrap(), elf);
        assert_eq!(fs::read(installed.join("videodock-recover")).unwrap(), helper);
        let mut selected = independent_helper(&installed.join("videodock")).unwrap();
        let mut selected_bytes = Vec::new();
        selected.read_to_end(&mut selected_bytes).unwrap();
        assert_eq!(selected_bytes, helper);
        drop(lease);
        drop(directory);
        restore_interrupted_install(stage.path(), &installed, &profile).unwrap();
        assert_eq!(fs::read(installed.join("videodock")).unwrap(), b"old desktop");
        assert_eq!(fs::read(installed.join("videodock-recover")).unwrap(), b"old helper");
        assert_eq!(fs::read(profile.join("history.txt")).unwrap(), b"history");
        let retained = parent.join(stage.path().file_name().unwrap().to_string_lossy()
            .replace(".videodock-install.", ".videodock-restored."));
        assert_eq!(fs::read(retained.join("videodock/videodock")).unwrap(), elf);
        assert_eq!(fs::read(retained.join("videodock/videodock-recover")).unwrap(), helper);
        assert_eq!(fs::read(independent).unwrap(), helper);
    }

    #[test]
    #[ignore = "requires a separately supplied historical Linux QA archive"]
    fn historical_linux_archive_prepares_both_exact_release_binaries() {
        let archive = PathBuf::from(std::env::var_os("VIDEODOCK_TEST_LINUX_ARCHIVE").unwrap());
        let stage = tempfile::tempdir().unwrap();
        fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let update = Update {
            version: "0.2.5".into(), url: String::new(),
            sha256: "ed739e1a5ae1e2bd264dce8a05723dd4b56088d98049610c34bd89683c55753f".into(),
            bytes: fs::metadata(&archive).unwrap().len(),
        };
        extract_update_installation(&archive, &update, stage.path()).unwrap();
        let candidate = stage.path().join("videodock");
        assert_eq!(file_sha256(&candidate.join("videodock")).unwrap(),
            "157310e78a12f0337bbb46eb186b7e3ee6d9d9e71c3f3955c5be4b26f7d69081");
        assert_eq!(file_sha256(&candidate.join("videodock-recover")).unwrap(),
            "fa7bcde68470c0d5a32e6a9fc99176a74a1f63d16d2f6507dac9ec12845cf52b");
        assert!(candidate.join("THIRD-PARTY-NOTICES.md").is_file());
        assert!(candidate.join("licenses/rust").is_dir());
    }

    #[test]
    fn installer_journal_can_use_caller_owned_directory_and_profile_locks() {
        use std::os::fd::AsRawFd;

        let home = tempfile::tempdir().unwrap();
        let parent = home.path().join(".local/lib");
        let installed = parent.join("videodock");
        let profile = home.path().join("profile");
        fs::create_dir_all(&installed).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&installed, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(installed.join("videodock"), b"previous").unwrap();
        fs::write(profile.join("history.txt"), b"history").unwrap();
        let stage = tempfile::Builder::new().prefix(".videodock-install.")
            .tempdir_in(&parent).unwrap();
        fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let candidate = stage.path().join("videodock");
        fs::create_dir(&candidate).unwrap();
        fs::set_permissions(&candidate, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(candidate.join("videodock"), b"candidate").unwrap();
        let directory = fs::File::open(&parent).unwrap();
        directory.try_lock().unwrap();
        let lease = crate::engine::lock_profile(&profile).unwrap();
        stage_journal_recovery(&parent);
        prepare_install_with_locks(stage.path(), &installed, &profile,
            directory.as_raw_fd(), lease.as_raw_fd()).unwrap();
        assert_eq!(inspect_install_locked(stage.path(), &installed, b".videodock-install.").unwrap().0,
            "before-exchange");
        assert_eq!(fs::read(installed.join("videodock")).unwrap(), b"previous");
        assert_eq!(fs::read(candidate.join("videodock")).unwrap(), b"candidate");
        assert_eq!(fs::read(profile.join("history.txt")).unwrap(), b"history");
        assert!(crate::engine::lock_profile(&profile).is_err());
    }

    #[test]
    fn independent_helper_requires_matching_private_version_and_rejects_symlinks() {
        use std::os::unix::fs::symlink;

        let home = tempfile::tempdir().unwrap();
        let lib = home.path().join(".local/lib");
        let install = lib.join("videodock");
        let root = lib.join("videodock-recovery");
        let version = root.join("e81d3b0e9d82feaaf5f6e55bdff24731d7eee08632ffa63801e6397290c5d20a");
        fs::create_dir_all(&install).unwrap();
        fs::create_dir_all(&version).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&version, fs::Permissions::from_mode(0o700)).unwrap();
        let installed = install.join("videodock");
        let bundled = install.join("videodock-recover");
        let helper = version.join("videodock-recover");
        fs::write(&installed, b"desktop").unwrap();
        fs::write(&bundled, b"helper").unwrap();
        fs::write(&helper, b"helper").unwrap();
        fs::set_permissions(&bundled, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();

        let mut selected = independent_helper(&installed).unwrap();
        let mut selected_bytes = Vec::new();
        selected.read_to_end(&mut selected_bytes).unwrap();
        assert_eq!(selected_bytes, b"helper");
        fs::write(&helper, b"changed").unwrap();
        assert!(independent_helper(&installed).is_err());
        fs::write(&helper, b"helper").unwrap();
        fs::set_permissions(&version, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(independent_helper(&installed).is_err());
        fs::set_permissions(&version, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_file(&helper).unwrap();
        symlink(&bundled, &helper).unwrap();
        assert!(independent_helper(&installed).is_err());
    }

    #[test]
    fn independent_helper_descriptor_executes_selected_file_after_path_replacement() {
        use std::os::fd::AsRawFd;

        let home = tempfile::tempdir().unwrap();
        let lib = home.path().join(".local/lib");
        let install = lib.join("videodock");
        let root = lib.join("videodock-recovery");
        fs::create_dir_all(&install).unwrap();
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let installed = install.join("videodock");
        let bundled = install.join("videodock-recover");
        fs::write(&installed, b"desktop").unwrap();
        fs::copy("/usr/bin/true", &bundled).unwrap();
        fs::set_permissions(&bundled, fs::Permissions::from_mode(0o755)).unwrap();
        let version = root.join(format!("{:x}", Sha256::digest(fs::read(&bundled).unwrap())));
        fs::create_dir(&version).unwrap();
        fs::set_permissions(&version, fs::Permissions::from_mode(0o700)).unwrap();
        let helper = version.join("videodock-recover");
        fs::copy(&bundled, &helper).unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        let selected = independent_helper(&installed).unwrap();
        fs::rename(&helper, version.join("previous")).unwrap();
        fs::copy("/usr/bin/false", &helper).unwrap();

        let status = std::process::Command::new(format!("/proc/self/fd/{}", selected.as_raw_fd()))
            .status().unwrap();
        assert!(status.success(), "selected descriptor must not follow the replaced path");
    }

    #[test]
    fn independent_helper_executes_verified_bytes_after_in_place_modification() {
        use std::os::fd::AsRawFd;

        let home = tempfile::tempdir().unwrap();
        let lib = home.path().join(".local/lib");
        let install = lib.join("videodock");
        let root = lib.join("videodock-recovery");
        fs::create_dir_all(&install).unwrap();
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let installed = install.join("videodock");
        let bundled = install.join("videodock-recover");
        fs::write(&installed, b"desktop").unwrap();
        fs::copy("/usr/bin/true", &bundled).unwrap();
        fs::set_permissions(&bundled, fs::Permissions::from_mode(0o755)).unwrap();
        let version = root.join(format!("{:x}", Sha256::digest(fs::read(&bundled).unwrap())));
        fs::create_dir(&version).unwrap();
        fs::set_permissions(&version, fs::Permissions::from_mode(0o700)).unwrap();
        let helper = version.join("videodock-recover");
        fs::copy(&bundled, &helper).unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        let selected = independent_helper(&installed).unwrap();
        fs::copy("/usr/bin/false", &helper).unwrap();

        let status = std::process::Command::new(format!("/proc/self/fd/{}", selected.as_raw_fd()))
            .status().unwrap();
        assert!(status.success(), "execution must use the bytes verified before modification");
    }

    #[test]
    fn running_helper_must_be_the_sealed_verified_executable() {
        use std::os::fd::AsRawFd;

        if let Some(installed) = std::env::var_os("VIDEODOCK_TEST_SEALED_HELPER") {
            verify_running_helper(Path::new(&installed)).unwrap();
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let lib = home.path().join(".local/lib");
        let install = lib.join("videodock");
        let root = lib.join("videodock-recovery");
        fs::create_dir_all(&install).unwrap();
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let installed = install.join("videodock");
        let bundled = install.join("videodock-recover");
        fs::write(&installed, b"desktop").unwrap();
        fs::copy(std::env::current_exe().unwrap(), &bundled).unwrap();
        fs::set_permissions(&bundled, fs::Permissions::from_mode(0o755)).unwrap();
        let version = root.join(file_sha256(&bundled).unwrap());
        fs::create_dir(&version).unwrap();
        fs::set_permissions(&version, fs::Permissions::from_mode(0o700)).unwrap();
        let helper = version.join("videodock-recover");
        fs::copy(&bundled, &helper).unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(verify_running_helper(&installed).is_err());
        let selected = independent_helper(&installed).unwrap();
        let status = std::process::Command::new(format!("/proc/self/fd/{}", selected.as_raw_fd()))
            .args(["--exact", "updater::linux::tests::running_helper_must_be_the_sealed_verified_executable"])
            .env("VIDEODOCK_TEST_SEALED_HELPER", &installed)
            .status().unwrap();
        assert!(status.success());
    }

    #[test]
    fn sealed_helper_rolls_back_failed_candidate_after_handoff() {
        use std::os::fd::AsRawFd;

        if let Some(path) = std::env::var_os("VIDEODOCK_TEST_UPDATE_HANDOFF") {
            let installed = std::env::var_os("VIDEODOCK_TEST_UPDATE_INSTALLED").unwrap();
            let error = apply_update_handoff(&[path, installed]).unwrap_err();
            assert!(format!("{error:#}").contains("Обновление отменено"), "{error:#}");
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let lib = home.path().join(".local/lib");
        let install = lib.join("videodock");
        let root = lib.join("videodock-recovery");
        let profile = home.path().join("profile");
        let updates = profile.join("updates");
        fs::create_dir_all(&install).unwrap();
        fs::create_dir(&root).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::create_dir(&updates).unwrap();
        for directory in [&root, &profile, &updates] {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let installed = install.join("videodock");
        let bundled = install.join("videodock-recover");
        fs::copy("/usr/bin/true", &installed).unwrap();
        fs::copy(std::env::current_exe().unwrap(), &bundled).unwrap();
        fs::set_permissions(&bundled, fs::Permissions::from_mode(0o755)).unwrap();
        let version = root.join(file_sha256(&bundled).unwrap());
        fs::create_dir(&version).unwrap();
        fs::set_permissions(&version, fs::Permissions::from_mode(0o700)).unwrap();
        let helper = version.join("videodock-recover");
        fs::copy(&bundled, &helper).unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(profile.join("history.txt"), b"saved history").unwrap();
        let entry = home.path().join(".local/bin/videodock");
        fs::create_dir(entry.parent().unwrap()).unwrap();
        fs::copy(&bundled, entry).unwrap();
        let bundle = super::super::cache_path(&profile, "999.0.0").unwrap();
        let candidate = fs::read("/usr/bin/false").unwrap();
        let new_helper = fs::read("/usr/bin/true").unwrap();
        let mut update = archive(&bundle, &[
            ("VideoDock-linux-arch-x86_64/bin/videodock", &candidate),
            ("VideoDock-linux-arch-x86_64/bin/videodock-recover", &new_helper),
            ("VideoDock-linux-arch-x86_64/licenses/license.txt", b"license"),
            ("VideoDock-linux-arch-x86_64/THIRD-PARTY-NOTICES.md", b"notices"),
        ]);
        update.url = "https://github.com/Nezeronxer/videodock/releases/download/v999.0.0/VideoDock-999.0.0-linux-arch-x86_64.tar.gz".into();
        let mut previous = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let previous_pid = previous.id();
        assert!(previous.wait().unwrap().success());
        let path = updates.join("handoff.json");
        let handoff = Handoff {
            current: installed.clone(), profile: profile.clone(), update, parent: previous_pid,
        };
        fs::write(&path, serde_json::to_vec(&handoff).unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let selected = independent_helper(&installed).unwrap();
        let output = std::process::Command::new(format!("/proc/self/fd/{}", selected.as_raw_fd()))
            .args(["--exact", "updater::linux::tests::sealed_helper_rolls_back_failed_candidate_after_handoff"])
            .env("HOME", home.path())
            .env("VIDEODOCK_TEST_UPDATE_HANDOFF", &path)
            .env("VIDEODOCK_TEST_UPDATE_INSTALLED", &installed)
            .output().unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr));
        assert_eq!(fs::read(&installed).unwrap(), fs::read("/usr/bin/true").unwrap());
        assert_eq!(file_sha256(&bundled).unwrap(), file_sha256(&helper).unwrap());
        assert_eq!(fs::read(profile.join("history.txt")).unwrap(), b"saved history");
        assert!(super::super::rejected(&profile, &handoff.update).unwrap(),
            "an update that failed startup must not be installed again");
        let restored = fs::read_dir(&lib).unwrap().filter_map(|entry| entry.ok()).find(|entry|
            entry.file_name().as_bytes().starts_with(b".videodock-restored.")).unwrap();
        assert_eq!(fs::read(restored.path().join("videodock/videodock")).unwrap(), candidate);
        assert_eq!(fs::read(restored.path().join("videodock/videodock-recover")).unwrap(), new_helper);
    }

    fn archive(path: &Path, entries: &[(&str, &[u8])]) -> Update {
        let output = fs::File::create(path).unwrap();
        let mut archive = tar::Builder::new(GzEncoder::new(output, Compression::fast()));
        for (name, bytes) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            archive.append_data(&mut header, name, *bytes).unwrap();
        }
        archive.into_inner().unwrap().finish().unwrap();
        let bytes = fs::read(path).unwrap();
        Update {
            version: "999.0.0".into(),
            url: String::new(),
            sha256: format!("{:x}", Sha256::digest(&bytes)),
            bytes: bytes.len() as u64,
        }
    }

    #[test]
    fn extracts_only_verified_unique_linux_binary() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("update.tar.gz");
        let output = dir.path().join("candidate");
        let name = "VideoDock-linux-arch-x86_64/bin/videodock";
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        let recovery = "VideoDock-linux-arch-x86_64/bin/videodock-recover";
        let update = archive(&bundle, &[(name, &elf), (recovery, b"not extracted")]);
        extract_binary(&bundle, &update, &output).unwrap();
        assert_eq!(fs::read(&output).unwrap(), elf);
        assert!(!dir.path().join(recovery).exists());

        let duplicate = archive(&bundle, &[(name, &elf), (name, &elf)]);
        assert!(extract_binary(&bundle, &duplicate, &output).is_err());
        assert_eq!(fs::read(&output).unwrap(), elf);

        let invalid = archive(&bundle, &[(name, b"not an ELF")]);
        assert!(extract_binary(&bundle, &invalid, &output).is_err());
        assert_eq!(fs::read(&output).unwrap(), elf);

        let mut corrupt = invalid;
        corrupt.sha256 = "00".repeat(32);
        assert!(extract_binary(&bundle, &corrupt, &output).is_err());
        assert_eq!(fs::read(&output).unwrap(), elf);
    }

    #[test]
    fn replacement_keeps_backup_and_invalid_archive_preserves_installed_binary() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("update.tar.gz");
        let installed = dir.path().join("videodock");
        let profile_directory = dir.path().join("profile");
        fs::create_dir(&profile_directory).unwrap();
        let profile = profile_directory.join("state.sqlite");
        fs::write(&installed, b"old executable").unwrap();
        fs::write(&profile, b"history").unwrap();
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        let update = archive(
            &bundle,
            &[("VideoDock-linux-arch-x86_64/bin/videodock", &elf)],
        );
        let backup = replace_binary(&bundle, &update, &installed, &profile_directory).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), elf);
        assert_eq!(fs::read(&backup).unwrap(), b"old executable");
        assert_eq!(fs::read(&profile).unwrap(), b"history");
        let mut bad = update;
        bad.sha256 = "00".repeat(32);
        assert!(replace_binary(&bundle, &bad, &installed, &profile_directory).is_err());
        assert_eq!(fs::read(&installed).unwrap(), elf);
        assert_eq!(fs::read(&backup).unwrap(), b"old executable");
        assert_eq!(fs::read(&profile).unwrap(), b"history");
    }

    #[test]
    fn replacement_refuses_running_legacy_binary() {
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("videodock");
        let profile = dir.path().join("profile");
        let bundle = dir.path().join("update.tar.gz");
        fs::create_dir(&profile).unwrap();
        fs::write(profile.join("state.sqlite"), b"history").unwrap();
        fs::copy("/usr/bin/sleep", &installed).unwrap();
        let old = fs::read(&installed).unwrap();
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        let update = archive(&bundle, &[("VideoDock-linux-arch-x86_64/bin/videodock", &elf)]);
        let mut running = std::process::Command::new(&installed).arg("30").spawn().unwrap();
        let result = replace_binary(&bundle, &update, &installed, &profile);
        let after = fs::read(&installed).unwrap();
        let stages: Vec<_> = fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with(".videodock-")).collect();
        running.kill().unwrap();
        running.wait().unwrap();
        assert!(result.is_err(), "updated a running legacy executable");
        assert_eq!(after, old);
        assert!(stages.is_empty());
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
        replace_binary(&bundle, &update, &installed, &profile).unwrap();
    }

    #[test]
    fn replacement_records_pending_transaction_and_both_binary_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("update.tar.gz");
        let installed = dir.path().join("videodock");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(&installed, b"old executable").unwrap();
        fs::write(profile.join("state.sqlite"), b"history").unwrap();
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        let update = archive(&bundle, &[("VideoDock-linux-arch-x86_64/bin/videodock", &elf)]);
        let backup = replace_binary(&bundle, &update, &installed, &profile).unwrap();
        let stage = backup.parent().unwrap();
        let transaction: serde_json::Value = serde_json::from_slice(
            &fs::read(stage.join("transaction.json")).unwrap()
        ).unwrap();
        assert_eq!(transaction["installed"], installed.to_str().unwrap());
        assert_eq!(transaction["profile"], profile.to_str().unwrap());
        assert_eq!(transaction["previous_sha256"], format!("{:x}", Sha256::digest(b"old executable")));
        assert_eq!(transaction["candidate_sha256"], format!("{:x}", Sha256::digest(elf)));
        assert_eq!(transaction["archive_sha256"], update.sha256);
        assert!(!stage.join("committed").exists());
    }

    #[test]
    fn pending_transaction_rejects_wrong_paths_and_modified_binaries() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("update.tar.gz");
        let installed = dir.path().join("videodock");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(&installed, b"previous").unwrap();
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        let update = archive(&bundle, &[("VideoDock-linux-arch-x86_64/bin/videodock", &elf)]);
        let backup = replace_binary(&bundle, &update, &installed, &profile).unwrap();
        let stage = backup.parent().unwrap();
        assert_eq!(validate_pending_transaction(stage, &installed, &profile).unwrap(), PendingPhase::Replaced);
        assert!(validate_pending_transaction(stage, &installed, dir.path()).is_err());
        let alias = dir.path().join(".videodock-update-alias");
        std::os::unix::fs::symlink(stage, &alias).unwrap();
        assert!(validate_pending_transaction(&alias, &installed, &profile).is_err());
        let journal = stage.join("transaction.json");
        let original = fs::read(&journal).unwrap();
        let mut forged: serde_json::Value = serde_json::from_slice(&original).unwrap();
        forged["profile"] = serde_json::json!(dir.path());
        fs::write(&journal, serde_json::to_vec(&forged).unwrap()).unwrap();
        assert!(validate_pending_transaction(stage, &installed, &profile).is_err());
        fs::write(&journal, original).unwrap();
        fs::write(&backup, b"changed").unwrap();
        assert!(validate_pending_transaction(stage, &installed, &profile).is_err());
        fs::write(&backup, b"previous").unwrap();
        fs::write(&installed, b"changed").unwrap();
        assert!(validate_pending_transaction(stage, &installed, &profile).is_err());
        fs::write(&installed, elf).unwrap();
        fs::set_permissions(stage.join("transaction.json"), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(validate_pending_transaction(stage, &installed, &profile).is_err());
        fs::set_permissions(stage.join("transaction.json"), fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(stage.join("committed"), b"not pending").unwrap();
        assert!(validate_pending_transaction(stage, &installed, &profile).is_err());
    }

    #[test]
    fn transaction_discovery_rejects_ambiguous_and_forged_markers() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("update.tar.gz");
        let installed = dir.path().join("videodock");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(&installed, b"previous").unwrap();
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        let update = archive(&bundle, &[("VideoDock-linux-arch-x86_64/bin/videodock", &elf)]);
        let backup = replace_binary(&bundle, &update, &installed, &profile).unwrap();
        let stage = backup.parent().unwrap();
        assert_eq!(find_pending_transaction(&installed, &profile).unwrap().as_deref(), Some(stage));

        let duplicate = dir.path().join(".videodock-update-second");
        fs::create_dir(&duplicate).unwrap();
        fs::set_permissions(&duplicate, fs::Permissions::from_mode(0o700)).unwrap();
        fs::copy(stage.join("transaction.json"), duplicate.join("transaction.json")).unwrap();
        assert!(find_pending_transaction(&installed, &profile).is_err());
        let marker = duplicate.join("committed");
        fs::write(&marker, b"forged").unwrap();
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(find_pending_transaction(&installed, &profile).is_err());
        fs::write(&marker, file_sha256(&duplicate.join("transaction.json")).unwrap()).unwrap();
        assert_eq!(find_pending_transaction(&installed, &profile).unwrap().as_deref(), Some(stage));
        fs::write(&marker, b"forged").unwrap();
        assert!(find_pending_transaction(&installed, &profile).is_err());
        assert_eq!(fs::read(&installed).unwrap(), elf);
    }

    #[test]
    fn update_with_another_profile_refuses_locked_installation() {
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("videodock");
        let profile = dir.path().join("other-profile");
        fs::create_dir(&profile).unwrap();
        fs::write(&installed, b"previous").unwrap();
        fs::write(profile.join("state.sqlite"), b"history").unwrap();
        let lock = lock_installation(&installed).unwrap();
        let update = Update {
            version: "999.0.0".into(), url: String::new(),
            sha256: "0".repeat(64), bytes: 0,
        };
        assert!(replace_and_start(&dir.path().join("missing"), &update, &installed, &profile,
            std::time::Duration::from_secs(1)).is_err());
        assert_eq!(fs::read(&installed).unwrap(), b"previous");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
        assert!(!profile.join("state.lock").exists());
        drop(lock);
    }

    #[test]
    #[ignore = "requires strace and ptrace"]
    fn interrupted_preparation_does_not_publish_a_pending_transaction() {
        use std::os::unix::process::ExitStatusExt;
        const ROOT: &str = "VIDEODOCK_TEST_PREPARATION_ROOT";
        if let Some(root) = std::env::var_os(ROOT) {
            let root = PathBuf::from(root);
            let bundle = root.join("update.tar.gz");
            let data = fs::read(&bundle).unwrap();
            let update = Update {
                version: "999.0.0".into(),
                url: String::new(),
                sha256: format!("{:x}", Sha256::digest(&data)),
                bytes: data.len() as u64,
            };
            replace_binary(&bundle, &update, &root.join("videodock"), &root.join("profile")).unwrap();
            panic!("strace did not interrupt preparation");
        }
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("videodock");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(&installed, b"previous").unwrap();
        fs::write(profile.join("state.sqlite"), b"history").unwrap();
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        archive(&dir.path().join("update.tar.gz"), &[("VideoDock-linux-arch-x86_64/bin/videodock", &elf)]);
        let output = std::process::Command::new("strace")
            .args(["-f", "-e", "trace=fsync", "-e", "inject=fsync:signal=SIGKILL:when=1"])
            .arg(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact",
                "updater::linux::tests::interrupted_preparation_does_not_publish_a_pending_transaction"])
            .env(ROOT, dir.path())
            .output().unwrap();
        assert!(output.status.signal() == Some(libc::SIGKILL) || output.status.code() == Some(137));
        let trace = String::from_utf8_lossy(&output.stderr);
        assert!(trace.contains("fsync(") && trace.contains("killed by SIGKILL"), "{trace}");
        assert_eq!(fs::read(&installed).unwrap(), b"previous");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
        assert_eq!(find_pending_transaction(&installed, &profile).unwrap(), None);
        assert!(fs::read_dir(dir.path()).unwrap().any(|entry| entry.unwrap().file_name()
            .as_encoded_bytes().starts_with(b".videodock-preparing-")));
    }

    #[test]
    #[ignore = "requires strace and ptrace"]
    fn interrupted_preparation_does_not_leave_installed_binary_hardlinked() {
        use std::os::unix::process::ExitStatusExt;
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("videodock");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(&installed, b"previous").unwrap();
        fs::write(profile.join("state.sqlite"), b"history").unwrap();
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        archive(&dir.path().join("update.tar.gz"), &[("VideoDock-linux-arch-x86_64/bin/videodock", &elf)]);
        let output = std::process::Command::new("strace")
            .args(["-f", "-e", "trace=renameat2", "-e", "inject=renameat2:signal=SIGKILL:when=1"])
            .arg(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact",
                "updater::linux::tests::interrupted_preparation_does_not_publish_a_pending_transaction"])
            .env("VIDEODOCK_TEST_PREPARATION_ROOT", dir.path())
            .output().unwrap();
        assert!(output.status.signal() == Some(libc::SIGKILL) || output.status.code() == Some(137));
        let trace = String::from_utf8_lossy(&output.stderr);
        assert!(trace.contains("renameat2(") && trace.contains("killed by SIGKILL"), "{trace}");
        assert_eq!(fs::metadata(&installed).unwrap().nlink(), 1);
        assert_eq!(fs::read(&installed).unwrap(), b"previous");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    }

    #[test]
    fn prepared_transaction_accepts_an_independent_identical_backup() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("update.tar.gz");
        let installed = dir.path().join("videodock");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(&installed, b"previous").unwrap();
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        let update = archive(&bundle, &[("VideoDock-linux-arch-x86_64/bin/videodock", &elf)]);
        let backup = replace_binary(&bundle, &update, &installed, &profile).unwrap();
        let stage = backup.parent().unwrap();
        fs::rename(&installed, stage.join("candidate")).unwrap();
        fs::copy(&backup, &installed).unwrap();
        assert_eq!(validate_pending_transaction(stage, &installed, &profile).unwrap(), PendingPhase::Prepared);
        recover_pending_transaction(stage, &installed, &profile).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"previous");
        assert_eq!(fs::read(&backup).unwrap(), b"previous");
    }

    #[test]
    fn pending_transaction_accepts_stage_before_atomic_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("update.tar.gz");
        let installed = dir.path().join("videodock");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(&installed, b"previous").unwrap();
        fs::write(profile.join("state.sqlite"), b"history").unwrap();
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        let update = archive(&bundle, &[("VideoDock-linux-arch-x86_64/bin/videodock", &elf)]);
        let backup = replace_binary(&bundle, &update, &installed, &profile).unwrap();
        let stage = backup.parent().unwrap();
        fs::rename(&installed, stage.join("candidate")).unwrap();
        fs::hard_link(&backup, &installed).unwrap();
        assert_eq!(validate_pending_transaction(stage, &installed, &profile).unwrap(), PendingPhase::Prepared);
        assert_eq!(fs::read(installed).unwrap(), b"previous");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
        recover_pending_transaction(stage, &dir.path().join("videodock"), &profile).unwrap();
        recover_pending_transaction(stage, &dir.path().join("videodock"), &profile).unwrap();
        fs::write(stage.join("candidate"), b"corrupt").unwrap();
        assert!(validate_pending_transaction(stage, &dir.path().join("videodock"), &profile).is_err());
    }

    #[test]
    fn recovery_resumes_before_and_after_binary_rename() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("update.tar.gz");
        let installed = dir.path().join("videodock");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(&installed, b"previous").unwrap();
        fs::write(profile.join("state.sqlite"), b"history").unwrap();
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        let update = archive(&bundle, &[("VideoDock-linux-arch-x86_64/bin/videodock", &elf)]);
        let backup = replace_binary(&bundle, &update, &installed, &profile).unwrap();
        let stage = backup.parent().unwrap();
        fs::hard_link(&backup, stage.join("restore-binary")).unwrap();
        assert_eq!(validate_pending_transaction(stage, &installed, &profile).unwrap(), PendingPhase::Restoring);
        recover_pending_transaction(stage, &installed, &profile).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"previous");
        fs::remove_file(&backup).unwrap();
        fs::hard_link(&installed, &backup).unwrap();
        fs::remove_file(stage.join("rolled-back")).unwrap();
        fs::write(profile.join("state.sqlite"), b"newer history").unwrap();
        assert_eq!(validate_pending_transaction(stage, &installed, &profile).unwrap(), PendingPhase::Restored);
        recover_pending_transaction(stage, &installed, &profile).unwrap();
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"newer history");
        assert_eq!(fs::read(&backup).unwrap(), b"previous");
    }

    #[test]
    #[ignore = "requires strace and ptrace"]
    fn interrupted_changed_profile_snapshot_is_retryable() {
        use std::os::unix::process::ExitStatusExt;
        const CHILD_STAGE: &str = "VIDEODOCK_TEST_CHANGED_STAGE";
        if let Some(stage) = std::env::var_os(CHILD_STAGE) {
            let installed = PathBuf::from(std::env::var_os("VIDEODOCK_TEST_INSTALLED").unwrap());
            let profile = PathBuf::from(std::env::var_os("VIDEODOCK_TEST_PROFILE").unwrap());
            let _ = recover_pending_transaction(Path::new(&stage), &installed, &profile);
            panic!("strace did not interrupt snapshot publication");
        }
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("update.tar.gz");
        let installed = dir.path().join("videodock");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(&installed, b"previous").unwrap();
        fs::write(profile.join("state.sqlite"), b"old history").unwrap();
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        let update = archive(&bundle, &[("VideoDock-linux-arch-x86_64/bin/videodock", &elf)]);
        let backup = replace_binary(&bundle, &update, &installed, &profile).unwrap();
        let stage = backup.parent().unwrap();
        fs::write(profile.join("state.sqlite"), b"new history").unwrap();
        let output = std::process::Command::new("strace")
            .args(["-f", "-e", "trace=renameat2", "-e", "inject=renameat2:signal=SIGKILL:when=1"])
            .arg(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "updater::linux::tests::interrupted_changed_profile_snapshot_is_retryable"])
            .env(CHILD_STAGE, stage)
            .env("VIDEODOCK_TEST_INSTALLED", &installed)
            .env("VIDEODOCK_TEST_PROFILE", &profile)
            .output().unwrap();
        assert!(output.status.signal() == Some(libc::SIGKILL) || output.status.code() == Some(137),
            "{}", String::from_utf8_lossy(&output.stderr));
        assert!(recover_discovered_transaction(&installed, &profile).is_err());
        assert!(fs::read(&installed).unwrap() == elf);
        assert_eq!(fs::read(&backup).unwrap(), b"previous");
        assert_eq!(fs::read(stage.join("profile/state.sqlite")).unwrap(), b"old history");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
        let snapshots = fs::read_dir(stage).unwrap().map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name().unwrap().as_encoded_bytes().starts_with(b"preserved-profile-"))
            .collect::<Vec<_>>();
        assert_eq!(snapshots.len(), 1);
        assert_eq!(fs::read(snapshots[0].join("profile/state.sqlite")).unwrap(), b"new history");
    }

    #[test]
    #[ignore = "requires strace and ptrace"]
    fn recovery_resumes_after_process_is_killed_at_filesystem_operations() {
        use std::os::unix::process::ExitStatusExt;
        const CHILD_STAGE: &str = "VIDEODOCK_TEST_RECOVERY_STAGE";
        if let Some(stage) = std::env::var_os(CHILD_STAGE) {
            let stage = PathBuf::from(stage);
            let installed = PathBuf::from(std::env::var_os("VIDEODOCK_TEST_INSTALLED").unwrap());
            let profile = PathBuf::from(std::env::var_os("VIDEODOCK_TEST_PROFILE").unwrap());
            recover_pending_transaction(&stage, &installed, &profile).unwrap();
            panic!("strace did not interrupt recovery");
        }

        for (syscall, when) in [("linkat", 1), ("rename", 1), ("renameat2", 1), ("renameat", 1)] {
            let dir = tempfile::tempdir().unwrap();
            let bundle = dir.path().join("update.tar.gz");
            let installed = dir.path().join("videodock");
            let profile = dir.path().join("profile");
            fs::create_dir(&profile).unwrap();
            fs::write(&installed, b"previous").unwrap();
            fs::write(profile.join("state.sqlite"), b"history").unwrap();
            let mut elf = [0u8; 64];
            elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
            elf[18..20].copy_from_slice(&62u16.to_le_bytes());
            let update = archive(&bundle, &[("VideoDock-linux-arch-x86_64/bin/videodock", &elf)]);
            let backup = replace_binary(&bundle, &update, &installed, &profile).unwrap();
            let stage = backup.parent().unwrap();
            let output = std::process::Command::new("strace")
                .args(["-f", "-e", &format!("trace={syscall}"),
                    "-e", &format!("inject={syscall}:signal=SIGKILL:when={when}")])
                .arg(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact",
                    "updater::linux::tests::recovery_resumes_after_process_is_killed_at_filesystem_operations"])
                .env(CHILD_STAGE, stage)
                .env("VIDEODOCK_TEST_INSTALLED", &installed)
                .env("VIDEODOCK_TEST_PROFILE", &profile)
                .output().unwrap();
            assert!(output.status.signal() == Some(libc::SIGKILL) || output.status.code() == Some(137),
                "{syscall}: {}", String::from_utf8_lossy(&output.stderr));
            let trace = String::from_utf8_lossy(&output.stderr);
            assert!(trace.contains(&format!("{syscall}(")) && trace.contains("killed by SIGKILL"),
                "{syscall}: {trace}");
            recover_discovered_transaction(&installed, &profile).unwrap();
            assert_eq!(fs::read(&installed).unwrap(), b"previous", "{syscall}");
            assert_eq!(fs::metadata(&installed).unwrap().nlink(), 1, "{syscall} {when}");
            assert_eq!(fs::read(&backup).unwrap(), b"previous", "{syscall}");
            assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history", "{syscall}");
            assert!(profile.join("updates").join(format!("rejected-{}", update.sha256)).is_file(), "{syscall}");
        }
    }

    #[test]
    #[ignore = "requires strace and ptrace"]
    fn resumed_recovery_syncs_directories_before_confirming_rollback() {
        const CHILD_STAGE: &str = "VIDEODOCK_TEST_SYNC_STAGE";
        if let Some(stage) = std::env::var_os(CHILD_STAGE) {
            let stage = PathBuf::from(stage);
            let installed = PathBuf::from(std::env::var_os("VIDEODOCK_TEST_INSTALLED").unwrap());
            let profile = PathBuf::from(std::env::var_os("VIDEODOCK_TEST_PROFILE").unwrap());
            recover_pending_transaction(&stage, &installed, &profile).unwrap();
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("update.tar.gz");
        let installed = dir.path().join("videodock");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(&installed, b"previous").unwrap();
        fs::write(profile.join("state.sqlite"), b"history").unwrap();
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        let update = archive(&bundle, &[("VideoDock-linux-arch-x86_64/bin/videodock", &elf)]);
        let backup = replace_binary(&bundle, &update, &installed, &profile).unwrap();
        let stage = backup.parent().unwrap();
        fs::hard_link(&backup, stage.join("restore-binary")).unwrap();
        fs::rename(stage.join("restore-binary"), &installed).unwrap();

        let failed_sync = std::process::Command::new("strace")
            .args(["-f", "-e", "trace=fsync", "-e", "inject=fsync:error=EIO:when=1"])
            .arg(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact",
                "updater::linux::tests::resumed_recovery_syncs_directories_before_confirming_rollback"])
            .env(CHILD_STAGE, stage)
            .env("VIDEODOCK_TEST_INSTALLED", &installed)
            .env("VIDEODOCK_TEST_PROFILE", &profile)
            .output().unwrap();
        assert!(!failed_sync.status.success());
        assert!(String::from_utf8_lossy(&failed_sync.stderr).contains("EIO"));
        assert!(!stage.join("rolled-back").exists());
        assert_eq!(fs::read(&installed).unwrap(), b"previous");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");

        for marker_exists in [false, true] {
            let output = std::process::Command::new("strace")
                .args(["-f", "-yy", "-e", "trace=fsync,renameat2"])
                .arg(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact",
                    "updater::linux::tests::resumed_recovery_syncs_directories_before_confirming_rollback"])
                .env(CHILD_STAGE, stage)
                .env("VIDEODOCK_TEST_INSTALLED", &installed)
                .env("VIDEODOCK_TEST_PROFILE", &profile)
                .output().unwrap();
            let trace = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{trace}");
            let parent_sync = trace.find(&format!("<{}>)", dir.path().display()))
                .expect("installation directory not synced");
            let stage_sync = trace.find(&format!("<{}>)", stage.display()))
                .expect("transaction directory not synced");
            if !marker_exists {
                let marker_write = trace.find("rolled-back").expect("rollback marker not written");
                assert!(parent_sync < marker_write, "installation synced after rollback marker");
            }
            assert!(parent_sync < trace.len() && stage_sync < trace.len());
            assert_eq!(fs::read(&installed).unwrap(), b"previous");
            assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
        }
    }

    #[test]
    fn recovery_restores_unchanged_profile_and_is_repeatable() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("update.tar.gz");
        let installed = dir.path().join("videodock");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(&installed, b"previous").unwrap();
        fs::write(profile.join("state.sqlite"), b"history").unwrap();
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        let update = archive(&bundle, &[("VideoDock-linux-arch-x86_64/bin/videodock", &elf)]);
        let backup = replace_binary(&bundle, &update, &installed, &profile).unwrap();
        let stage = backup.parent().unwrap();

        fs::write(profile.join("state.sqlite"), b"new data").unwrap();
        assert!(recover_pending_transaction(stage, &installed, &profile).is_err());
        assert!(fs::read(&installed).unwrap() == elf);
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new data");
        fs::write(profile.join("state.sqlite"), b"history").unwrap();
        let lease = crate::engine::lock_profile(&profile).unwrap();
        assert!(recover_pending_transaction(stage, &installed, &profile).is_err());
        lease.unlock().unwrap();
        drop(lease);
        recover_pending_transaction(stage, &installed, &profile).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"previous");
        assert_eq!(fs::read(&backup).unwrap(), b"previous");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
        recover_pending_transaction(stage, &installed, &profile).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"previous");
    }

    #[test]
    fn next_update_can_start_after_recovery_keeps_backup() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("update.tar.gz");
        let installed = dir.path().join("videodock");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(&installed, b"previous").unwrap();
        fs::write(profile.join("state.sqlite"), b"history").unwrap();
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        let update = archive(&bundle, &[("VideoDock-linux-arch-x86_64/bin/videodock", &elf)]);
        let backup = replace_binary(&bundle, &update, &installed, &profile).unwrap();
        let stage = backup.parent().unwrap();
        recover_pending_transaction(stage, &installed, &profile).unwrap();
        assert_eq!(fs::metadata(&installed).unwrap().nlink(), 1);
        assert_eq!(fs::read(&backup).unwrap(), b"previous");
        recover_pending_transaction(stage, &installed, &profile).unwrap();
        let next = replace_binary(&bundle, &update, &installed, &profile).unwrap();
        assert_eq!(fs::read(&next).unwrap(), b"previous");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    }

    #[test]
    #[ignore = "requires isolated Xvfb, a prepared GUI archive, and manual window verification"]
    fn gui_candidate_retains_lock_after_update() {
        let root = PathBuf::from(std::env::var_os("VIDEODOCK_GUI_UPDATE_TEST_ROOT").unwrap());
        assert!(root.is_absolute() && root.canonicalize().unwrap() == root);
        assert_eq!(root.parent(), Some(Path::new("/tmp")));
        assert!(root.file_name().unwrap().as_encoded_bytes().starts_with(b"videodock-gui-update-"));
        let installed = root.join("home/.local/lib/videodock/videodock");
        let profile = root.join("profile");
        let bundle = root.join("candidate.tar.gz");
        let update = Update {
            version: "999.0.0".into(),
            url: String::new(),
            sha256: file_sha256(&bundle).unwrap(),
            bytes: fs::metadata(&bundle).unwrap().len(),
        };
        replace_and_start(&bundle, &update, &installed, &profile,
            std::time::Duration::from_secs(60)).unwrap();
        let stage = fs::read_dir(installed.parent().unwrap()).unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.file_name().unwrap().as_encoded_bytes().starts_with(b".videodock-update-"))
            .unwrap();
        assert!(stage.join("committed").is_file());
        let lock = fs::File::open(root.join("home/.local/lib")).unwrap();
        assert!(lock.try_lock().is_err(), "running GUI did not retain installer lock");
        fs::write(root.join("ready"), fs::read(stage.join("ready")).unwrap()).unwrap();
    }

    #[test]
    #[ignore = "requires isolated Xvfb, a prepared GUI archive, and manual window verification"]
    fn gui_pair_candidate_retains_lock_after_update() {
        let root = PathBuf::from(std::env::var_os("VIDEODOCK_GUI_UPDATE_TEST_ROOT").unwrap());
        assert!(root.is_absolute() && root.canonicalize().unwrap() == root);
        assert_eq!(root.parent(), Some(Path::new("/tmp")));
        assert!(root.file_name().unwrap().as_encoded_bytes().starts_with(b"videodock-gui-pair-"));
        let installed = root.join("home/.local/lib/videodock/videodock");
        let profile = root.join("profile");
        if std::env::var_os("VIDEODOCK_GUI_RECOVER").is_some() {
            launch_with_recovery(&installed, &profile).unwrap();
            return;
        }
        let bundle = root.join("candidate.tar.gz");
        let update = Update {
            version: "999.0.0".into(), url: String::new(),
            sha256: file_sha256(&bundle).unwrap(),
            bytes: fs::metadata(&bundle).unwrap().len(),
        };
        stage_journal_recovery(installed.parent().unwrap().parent().unwrap());
        replace_pair_and_start(&bundle, &update, &installed, &profile,
            std::time::Duration::from_secs(90)).unwrap();
        let lib = installed.parent().unwrap().parent().unwrap();
        let backup = fs::read_dir(lib).unwrap().map(|entry| entry.unwrap().path())
            .find(|path| path.file_name().unwrap().as_encoded_bytes().starts_with(b".videodock-backup."))
            .unwrap();
        let lock = fs::File::open(lib).unwrap();
        assert!(lock.try_lock().is_err(), "running GUI did not retain installer lock");
        fs::write(root.join("ready"), fs::read(backup.join("ready")).unwrap()).unwrap();
    }

    #[test]
    #[ignore = "requires strace and ptrace"]
    fn killed_pair_update_after_ready_retains_lock_and_recovers() {
        const ROOT: &str = "VIDEODOCK_TEST_PAIR_CRASH_ROOT";
        if let Some(root) = std::env::var_os(ROOT) {
            let root = PathBuf::from(root);
            let bundle = root.join("update.tar.gz");
            let update = Update {
                version: "999.0.0".into(), url: String::new(),
                sha256: file_sha256(&bundle).unwrap(),
                bytes: fs::metadata(&bundle).unwrap().len(),
            };
            stage_journal_recovery(&root.join(".local/lib"));
            replace_pair_and_start(&bundle, &update, &root.join(".local/lib/videodock/videodock"),
                &root.join("profile"), std::time::Duration::from_secs(20)).unwrap();
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let lib = home.path().join(".local/lib");
        let installed = lib.join("videodock");
        let profile = home.path().join("profile");
        fs::create_dir_all(&installed).unwrap();
        fs::create_dir(&profile).unwrap();
        for path in [&lib, &installed, &profile] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::copy("/usr/bin/true", installed.join("videodock")).unwrap();
        fs::write(installed.join("videodock-recover"), b"old recovery").unwrap();
        fs::write(profile.join("history.txt"), b"saved history").unwrap();
        let source = home.path().join("ready.c");
        let binary = home.path().join("ready");
        fs::write(&source, r#"
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
int main(void) {
    const char *stage = getenv("VIDEODOCK_UPDATE_STAGE");
    if (!stage || chdir(stage)) return 2;
    FILE *f = fopen("ready.pending", "wx");
    if (!f) return 3;
    if (fprintf(f, "%ld", (long)getpid()) < 0 || fclose(f) || rename("ready.pending", "ready")) return 4;
    sleep(30);
    return 0;
}
"#).unwrap();
        assert!(std::process::Command::new("cc").arg("-o").arg(&binary).arg(&source).status().unwrap().success());
        let candidate = fs::read(&binary).unwrap();
        let helper = fs::read("/usr/bin/false").unwrap();
        let bundle = home.path().join("update.tar.gz");
        archive(&bundle, &[
            ("VideoDock-linux-arch-x86_64/bin/videodock", &candidate),
            ("VideoDock-linux-arch-x86_64/bin/videodock-recover", &helper),
            ("VideoDock-linux-arch-x86_64/licenses/license.txt", b"license"),
            ("VideoDock-linux-arch-x86_64/THIRD-PARTY-NOTICES.md", b"notices"),
        ]);
        let mut tracer = std::process::Command::new("strace")
            .args(["-f", "-e", "trace=renameat2", "-e", "inject=renameat2:signal=SIGKILL:when=7"])
            .arg(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact",
                "updater::linux::tests::killed_pair_update_after_ready_retains_lock_and_recovers"])
            .env(ROOT, home.path()).stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()).spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let stage = loop {
            if let Some(stage) = fs::read_dir(&lib).unwrap().filter_map(|entry| entry.ok()).find(|entry|
                entry.file_name().as_bytes().starts_with(b".videodock-install.")
                    && entry.path().join("ready").is_file()) {
                break stage.path();
            }
            assert!(tracer.try_wait().unwrap().is_none() && std::time::Instant::now() < deadline,
                "traced update exited before readiness");
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let pid: libc::pid_t = fs::read_to_string(stage.join("ready")).unwrap().parse().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(4));
        let directory = fs::File::open(&lib).unwrap();
        let protected = directory.try_lock().is_err();
        unsafe { libc::kill(pid, libc::SIGKILL); }
        let output = tracer.wait_with_output().unwrap();
        let trace = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && trace.contains("SIGKILL")
            && trace.contains(".videodock-backup."), "{trace}");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while directory.try_lock().is_err() {
            assert!(std::time::Instant::now() < deadline, "candidate did not release lock");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        drop(directory);
        assert!(protected, "running candidate did not retain installation lock");
        assert_eq!(inspect_interrupted_install(&stage, &installed).unwrap(), "after-exchange");
        assert_eq!(
            fs::read_to_string(stage.join("committed")).unwrap(),
            file_sha256(&stage.join("installation.json")).unwrap(),
            "confirmed update must be durably identifiable before backup publication"
        );
        fs::write(profile.join("history.txt"), b"new history").unwrap();
        assert!(restore_interrupted_install(&stage, &installed, &profile).is_err());
        assert_eq!(fs::read(profile.join("history.txt")).unwrap(), b"new history");
        assert_eq!(fs::read(installed.join("videodock")).unwrap(), candidate);
        let copies: Vec<_> = fs::read_dir(&stage).unwrap().filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().as_bytes().starts_with(b"preserved-profile-"))
            .collect();
        assert_eq!(copies.len(), 1);
        assert_eq!(fs::read(copies[0].path().join("profile/history.txt")).unwrap(), b"new history");
        assert!(restore_interrupted_install(&stage, &installed, &profile).is_err());
        assert_eq!(fs::read_dir(&stage).unwrap().filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().as_bytes().starts_with(b"preserved-profile-")).count(), 1);
        finish_confirmed_install(&stage, &installed, &profile).unwrap();
        assert_eq!(fs::read(installed.join("videodock")).unwrap(), candidate);
        assert_eq!(fs::read(installed.join("videodock-recover")).unwrap(), helper);
        assert_eq!(fs::read(profile.join("history.txt")).unwrap(), b"new history");
        let retained = fs::read_dir(&lib).unwrap().filter_map(|entry| entry.ok()).find(|entry|
            entry.file_name().as_bytes().starts_with(b".videodock-backup.")).unwrap().path();
        assert_eq!(fs::read(retained.join("videodock/videodock")).unwrap(), fs::read("/usr/bin/true").unwrap());
        assert_eq!(fs::read(retained.join("videodock/videodock-recover")).unwrap(), b"old recovery");
    }

    #[test]
    #[ignore = "requires strace and ptrace"]
    fn pair_update_exchange_io_error_preserves_versions_and_profile() {
        const ROOT: &str = "VIDEODOCK_TEST_PAIR_IO_ROOT";
        if let Some(root) = std::env::var_os(ROOT) {
            let root = PathBuf::from(root);
            let bundle = root.join("update.tar.gz");
            let update = Update {
                version: "999.0.0".into(), url: String::new(),
                sha256: file_sha256(&bundle).unwrap(),
                bytes: fs::metadata(&bundle).unwrap().len(),
            };
            stage_journal_recovery(&root.join(".local/lib"));
            assert!(replace_pair_and_start(&bundle, &update, &root.join(".local/lib/videodock/videodock"),
                &root.join("profile"), std::time::Duration::from_secs(5)).is_err());
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let lib = home.path().join(".local/lib");
        let installed = lib.join("videodock");
        let profile = home.path().join("profile");
        fs::create_dir_all(&installed).unwrap();
        fs::create_dir(&profile).unwrap();
        for path in [&lib, &installed, &profile] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let old = fs::read("/usr/bin/true").unwrap();
        let candidate = fs::read("/usr/bin/false").unwrap();
        fs::write(installed.join("videodock"), &old).unwrap();
        fs::set_permissions(installed.join("videodock"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(installed.join("videodock-recover"), b"old recovery").unwrap();
        fs::write(profile.join("history.txt"), b"saved history").unwrap();
        let bundle = home.path().join("update.tar.gz");
        archive(&bundle, &[
            ("VideoDock-linux-arch-x86_64/bin/videodock", &candidate),
            ("VideoDock-linux-arch-x86_64/bin/videodock-recover", &old),
            ("VideoDock-linux-arch-x86_64/licenses/license.txt", b"license"),
            ("VideoDock-linux-arch-x86_64/THIRD-PARTY-NOTICES.md", b"notices"),
        ]);
        let output = std::process::Command::new("strace")
            .args(["-f", "-e", "trace=renameat2", "-e", "inject=renameat2:error=EIO:when=5"])
            .arg(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact",
                "updater::linux::tests::pair_update_exchange_io_error_preserves_versions_and_profile"])
            .env(ROOT, home.path()).output().unwrap();
        let trace = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{trace}\n{}", String::from_utf8_lossy(&output.stdout));
        assert!(trace.lines().any(|line| line.contains("RENAME_EXCHANGE") && line.contains("EIO")
            && line.contains("INJECTED")), "{trace}");
        let stage = fs::read_dir(&lib).unwrap().filter_map(|entry| entry.ok()).find(|entry|
            entry.file_name().as_bytes().starts_with(b".videodock-install.")).unwrap().path();
        assert_eq!(inspect_interrupted_install(&stage, &installed).unwrap(), "before-exchange");
        assert_eq!(fs::read(installed.join("videodock")).unwrap(), old);
        assert_eq!(fs::read(installed.join("videodock-recover")).unwrap(), b"old recovery");
        assert_eq!(fs::read(stage.join("videodock/videodock")).unwrap(), candidate);
        assert_eq!(fs::read(stage.join("videodock/videodock-recover")).unwrap(), old);
        assert_eq!(fs::read(profile.join("history.txt")).unwrap(), b"saved history");
        assert!(std::process::Command::new(installed.join("videodock")).status().unwrap().success());
        restore_interrupted_install(&stage, &installed, &profile).unwrap();
        let retained = fs::read_dir(&lib).unwrap().filter_map(|entry| entry.ok()).find(|entry|
            entry.file_name().as_bytes().starts_with(b".videodock-restored.")).unwrap().path();
        assert_eq!(fs::read(retained.join("videodock/videodock")).unwrap(), candidate);
        assert_eq!(fs::read(retained.join("videodock/videodock-recover")).unwrap(), old);
        assert_eq!(fs::read(installed.join("videodock")).unwrap(), old);
        assert_eq!(fs::read(profile.join("history.txt")).unwrap(), b"saved history");
    }

    #[test]
    #[ignore = "requires strace and ptrace"]
    fn pair_update_sync_error_after_exchange_preserves_recovery() {
        const ROOT: &str = "VIDEODOCK_TEST_PAIR_SYNC_ROOT";
        const TEST: &str = "updater::linux::tests::pair_update_sync_error_after_exchange_preserves_recovery";
        if let Some(root) = std::env::var_os(ROOT) {
            let root = PathBuf::from(root);
            let bundle = root.join("update.tar.gz");
            let update = Update {
                version: "999.0.0".into(), url: String::new(),
                sha256: file_sha256(&bundle).unwrap(),
                bytes: fs::metadata(&bundle).unwrap().len(),
            };
            stage_journal_recovery(&root.join(".local/lib"));
            assert!(replace_pair_and_start(&bundle, &update, &root.join(".local/lib/videodock/videodock"),
                &root.join("profile"), std::time::Duration::from_secs(5)).is_err());
            return;
        }
        let old = fs::read("/usr/bin/true").unwrap();
        let candidate = fs::read("/usr/bin/false").unwrap();
        let mut sync_number = 0;
        for inject in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let lib = home.path().join(".local/lib");
            let installed = lib.join("videodock");
            let profile = home.path().join("profile");
            fs::create_dir_all(&installed).unwrap();
            fs::create_dir(&profile).unwrap();
            for path in [&lib, &installed, &profile] {
                fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
            }
            fs::copy("/usr/bin/true", installed.join("videodock")).unwrap();
            fs::write(installed.join("videodock-recover"), b"old recovery").unwrap();
            fs::write(profile.join("history.txt"), b"saved history").unwrap();
            archive(&home.path().join("update.tar.gz"), &[
                ("VideoDock-linux-arch-x86_64/bin/videodock", &candidate),
                ("VideoDock-linux-arch-x86_64/bin/videodock-recover", &old),
                ("VideoDock-linux-arch-x86_64/licenses/license.txt", b"license"),
                ("VideoDock-linux-arch-x86_64/THIRD-PARTY-NOTICES.md", b"notices"),
            ]);
            let mut tracer = std::process::Command::new("strace");
            tracer.args(["-f", "-e", "trace=renameat2,fsync"]);
            if inject {
                tracer.args(["-e", &format!("inject=fsync:error=EIO:when={sync_number}")]);
            }
            let output = tracer.arg(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", TEST]).env(ROOT, home.path()).output().unwrap();
            let trace = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{trace}\n{}", String::from_utf8_lossy(&output.stdout));
            let mut count = 0;
            let mut exchanged = false;
            let mut checked = false;
            for line in trace.lines() {
                if line.contains("RENAME_EXCHANGE") && line.contains("= 0") && !exchanged {
                    exchanged = true;
                } else if line.contains("fsync(") {
                    count += 1;
                    if exchanged {
                        if inject {
                            assert!(line.contains("EIO") && line.contains("INJECTED"), "{trace}");
                        } else {
                            sync_number = count;
                        }
                        checked = true;
                        break;
                    }
                }
            }
            assert!(checked, "{trace}");
            if !inject {
                continue;
            }
            let stage = fs::read_dir(&lib).unwrap().filter_map(|entry| entry.ok()).find(|entry|
                entry.file_name().as_bytes().starts_with(b".videodock-install.")).unwrap().path();
            assert_eq!(inspect_interrupted_install(&stage, &installed).unwrap(), "after-exchange");
            assert_eq!(fs::read(installed.join("videodock")).unwrap(), candidate);
            assert_eq!(fs::read(installed.join("videodock-recover")).unwrap(), old);
            assert_eq!(fs::read(stage.join("videodock/videodock")).unwrap(), old);
            assert_eq!(fs::read(stage.join("videodock/videodock-recover")).unwrap(), b"old recovery");
            assert_eq!(fs::read(profile.join("history.txt")).unwrap(), b"saved history");
            restore_interrupted_install(&stage, &installed, &profile).unwrap();
            restore_interrupted_install(&stage, &installed, &profile).unwrap();
            let retained = fs::read_dir(&lib).unwrap().filter_map(|entry| entry.ok()).find(|entry|
                entry.file_name().as_bytes().starts_with(b".videodock-restored.")).unwrap().path();
            assert_eq!(fs::read(retained.join("videodock/videodock")).unwrap(), candidate);
            assert_eq!(fs::read(retained.join("videodock/videodock-recover")).unwrap(), old);
            assert_eq!(fs::read(installed.join("videodock")).unwrap(), old);
            assert_eq!(fs::read(installed.join("videodock-recover")).unwrap(), b"old recovery");
            assert_eq!(fs::read(profile.join("history.txt")).unwrap(), b"saved history");
        }
    }

    #[test]
    fn pair_update_keeps_previous_pair_and_running_process_holds_lock() {
        let home = tempfile::tempdir().unwrap();
        let lib = home.path().join(".local/lib");
        let installation = lib.join("videodock");
        let profile = home.path().join("profile");
        fs::create_dir_all(&installation).unwrap();
        fs::create_dir(&profile).unwrap();
        for path in [&lib, &installation, &profile] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let installed = installation.join("videodock");
        fs::copy("/usr/bin/true", &installed).unwrap();
        fs::write(installation.join("videodock-recover"), b"old recovery").unwrap();
        fs::write(profile.join("history.txt"), b"saved history").unwrap();
        let source = home.path().join("ready.c");
        let binary = home.path().join("ready");
        fs::write(&source, r#"
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
int main(void) {
    const char *stage = getenv("VIDEODOCK_UPDATE_STAGE");
    if (!stage || chdir(stage)) return 2;
    FILE *f = fopen("ready.pending", "wx");
    if (!f) return 3;
    if (fprintf(f, "%ld", (long)getpid()) < 0 || fclose(f) || rename("ready.pending", "ready")) return 4;
    sleep(30);
    return 0;
}
"#).unwrap();
        assert!(std::process::Command::new("cc").arg("-o").arg(&binary).arg(&source).status().unwrap().success());
        let candidate = fs::read(&binary).unwrap();
        let helper = fs::read("/usr/bin/false").unwrap();
        let bundle = home.path().join("update.tar.gz");
        let update = archive(&bundle, &[
            ("VideoDock-linux-arch-x86_64/bin/videodock", &candidate),
            ("VideoDock-linux-arch-x86_64/bin/videodock-recover", &helper),
            ("VideoDock-linux-arch-x86_64/licenses/license.txt", b"license"),
            ("VideoDock-linux-arch-x86_64/THIRD-PARTY-NOTICES.md", b"notices"),
        ]);
        stage_journal_recovery(&lib);
        replace_pair_and_start(&bundle, &update, &installed, &profile,
            std::time::Duration::from_secs(10)).unwrap();
        let backup = fs::read_dir(&lib).unwrap().filter_map(|entry| entry.ok()).find(|entry|
            entry.file_name().as_bytes().starts_with(b".videodock-backup.")).unwrap().path();
        let pid: libc::pid_t = fs::read_to_string(backup.join("ready")).unwrap().parse().unwrap();
        let directory = fs::File::open(&lib).unwrap();
        let protected = directory.try_lock().is_err();
        unsafe { libc::kill(pid, libc::SIGKILL); libc::waitpid(pid, std::ptr::null_mut(), 0); }
        assert!(protected, "running candidate did not retain installation lock");
        assert_eq!(fs::read(&installed).unwrap(), candidate);
        assert_eq!(fs::read(installation.join("videodock-recover")).unwrap(), helper);
        assert_eq!(fs::read(backup.join("videodock/videodock")).unwrap(), fs::read("/usr/bin/true").unwrap());
        assert_eq!(fs::read(backup.join("videodock/videodock-recover")).unwrap(), b"old recovery");
        assert_eq!(fs::read(profile.join("history.txt")).unwrap(), b"saved history");
        assert!(directory.try_lock().is_ok());
    }

    #[test]
    fn confirmed_startup_commits_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let installation = dir.path().join(".local/lib/videodock");
        fs::create_dir_all(&installation).unwrap();
        let installed = installation.join("videodock");
        let bundle = dir.path().join("update.tar.gz");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(&installed, b"previous").unwrap();
        let source = dir.path().join("ready.c");
        let binary = dir.path().join("ready");
        fs::write(&source, r#"
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
int main(void) {
    const char *stage = getenv("VIDEODOCK_UPDATE_STAGE");
    if (!stage || chdir(stage)) return 2;
    FILE *f = fopen("ready.pending", "wx");
    if (!f) return 3;
    if (fprintf(f, "%ld", (long)getpid()) < 0 || fclose(f) || rename("ready.pending", "ready")) return 4;
    sleep(5);
    return 0;
}
"#).unwrap();
        assert!(std::process::Command::new("cc").arg("-o").arg(&binary).arg(&source).status().unwrap().success());
        let executable = fs::read(binary).unwrap();
        let update = archive(&bundle, &[("VideoDock-linux-arch-x86_64/bin/videodock", &executable)]);
        replace_and_start(&bundle, &update, &installed, &profile, std::time::Duration::from_secs(4)).unwrap();
        let stage = fs::read_dir(&installation).unwrap().map(|entry| entry.unwrap().path())
            .find(|path| path.file_name().unwrap().as_encoded_bytes().starts_with(b".videodock-update-")).unwrap();
        let pid: libc::pid_t = fs::read_to_string(stage.join("ready")).unwrap().parse().unwrap();
        let directory = fs::File::open(installation.parent().unwrap()).unwrap();
        let protected = directory.try_lock().is_err();
        unsafe { libc::kill(pid, libc::SIGKILL); libc::waitpid(pid, std::ptr::null_mut(), 0); }
        directory.try_lock().unwrap();
        assert!(protected, "running updated application did not retain installer lock");
        assert_eq!(
            fs::read_to_string(stage.join("committed")).unwrap(),
            format!("{:x}", Sha256::digest(fs::read(stage.join("transaction.json")).unwrap()))
        );
    }

    #[test]
    fn commit_validation_failure_leaves_started_process_and_profile_intact() {
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("videodock");
        let bundle = dir.path().join("update.tar.gz");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(&installed, b"previous").unwrap();
        fs::write(profile.join("state.sqlite"), b"old history").unwrap();
        let source = dir.path().join("started.c");
        let binary = dir.path().join("started");
        fs::write(&source, r#"
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
#include <sys/file.h>
#include <fcntl.h>
int main(void) {
    char path[4096];
    const char *stage = getenv("VIDEODOCK_UPDATE_STAGE");
    const char *profile = getenv("VIDEODOCK_DATA_DIR");
    if (!stage || !profile) return 2;
    if (snprintf(path, sizeof(path), "%s/state.lock", profile) >= sizeof(path)) return 3;
    int lock = open(path, O_CREAT | O_RDWR, 0600);
    if (lock < 0 || flock(lock, LOCK_EX | LOCK_NB)) return 4;
    if (snprintf(path, sizeof(path), "%s/state.sqlite", profile) >= sizeof(path)) return 5;
    FILE *f = fopen(path, "w");
    if (!f) return 6;
    fputs("new history", f); fclose(f);
    if (snprintf(path, sizeof(path), "%s/committed", stage) >= sizeof(path)) return 7;
    f = fopen(path, "w");
    if (!f) return 8;
    fputs("invalid", f); fclose(f);
    if (chdir(stage)) return 9;
    f = fopen("ready.pending", "wx");
    if (!f) return 10;
    if (fprintf(f, "%ld", (long)getpid()) < 0 || fclose(f) || rename("ready.pending", "ready")) return 11;
    sleep(30);
    return 0;
}
"#).unwrap();
        assert!(std::process::Command::new("cc").arg("-o").arg(&binary).arg(&source).status().unwrap().success());
        let executable = fs::read(binary).unwrap();
        let update = archive(&bundle, &[("VideoDock-linux-arch-x86_64/bin/videodock", &executable)]);
        let result = replace_and_start(&bundle, &update, &installed, &profile, std::time::Duration::from_secs(4));
        let stage = fs::read_dir(dir.path()).unwrap().map(|entry| entry.unwrap().path())
            .find(|path| path.file_name().unwrap().as_encoded_bytes().starts_with(b".videodock-update-")).unwrap();
        let pid: libc::pid_t = fs::read_to_string(stage.join("ready")).unwrap().parse().unwrap();
        let alive = unsafe { libc::kill(pid, 0) == 0 };
        let profile_locked = crate::engine::lock_profile(&profile).is_err();
        let history = fs::read(profile.join("state.sqlite")).unwrap();
        let current = fs::read(&installed).unwrap();
        unsafe { libc::kill(pid, libc::SIGKILL); libc::waitpid(pid, std::ptr::null_mut(), 0); }
        assert!(result.is_err());
        assert!(alive && profile_locked);
        assert_eq!(history, b"new history");
        assert_eq!(current, executable);
        assert_eq!(fs::read(stage.join("previous")).unwrap(), b"previous");
    }

    #[test]
    fn interrupted_helper_leaves_pending_transaction_and_recovery_data() {
        if let Some(root) = std::env::var_os("VIDEODOCK_TEST_INTERRUPTION_ROOT") {
            let root = PathBuf::from(root);
            let bundle = root.join("update.tar.gz");
            let data = fs::read(&bundle).unwrap();
            let update = Update {
                version: "999.0.0".into(),
                url: String::new(),
                sha256: format!("{:x}", Sha256::digest(&data)),
                bytes: data.len() as u64,
            };
            let _ = replace_and_start(&bundle, &update, &root.join("videodock"), &root.join("profile"), std::time::Duration::from_secs(10));
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(root.path().join("videodock"), b"previous").unwrap();
        fs::write(profile.join("state.sqlite"), b"old history").unwrap();
        let source = root.path().join("candidate.c");
        let binary = root.path().join("candidate");
        fs::write(&source, r#"
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
int main(void) {
    char path[4096];
    const char *profile = getenv("VIDEODOCK_DATA_DIR");
    if (!profile || snprintf(path, sizeof(path), "%s/state.sqlite", profile) >= sizeof(path)) return 2;
    FILE *f = fopen(path, "w");
    if (!f) return 3;
    fputs("new history", f); fclose(f);
    if (snprintf(path, sizeof(path), "%s/started", profile) >= sizeof(path)) return 2;
    f = fopen(path, "w");
    if (!f) return 3;
    fprintf(f, "%ld", (long)getpid()); fclose(f);
    sleep(10);
    return 0;
}
"#).unwrap();
        assert!(std::process::Command::new("cc").arg("-o").arg(&binary).arg(&source).status().unwrap().success());
        let executable = fs::read(binary).unwrap();
        let update = archive(&root.path().join("update.tar.gz"), &[("VideoDock-linux-arch-x86_64/bin/videodock", &executable)]);
        let mut helper = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "updater::linux::tests::interrupted_helper_leaves_pending_transaction_and_recovery_data"])
            .env("VIDEODOCK_TEST_INTERRUPTION_ROOT", root.path())
            .spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let candidate_pid = loop {
            if let Some(pid) = fs::read_to_string(profile.join("started")).ok().and_then(|s| s.parse::<libc::pid_t>().ok()) {
                break Some(pid);
            }
            if std::time::Instant::now() >= deadline {
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        helper.kill().unwrap();
        helper.wait().unwrap();
        if let Some(pid) = candidate_pid { unsafe { libc::kill(pid, libc::SIGKILL); } }
        assert!(candidate_pid.is_some(), "candidate did not start");
        let stage = fs::read_dir(root.path()).unwrap().map(|entry| entry.unwrap().path())
            .find(|path| path.file_name().unwrap().as_encoded_bytes().starts_with(b".videodock-update-")).unwrap();
        let transaction: serde_json::Value = serde_json::from_slice(&fs::read(stage.join("transaction.json")).unwrap()).unwrap();
        assert_eq!(transaction["archive_sha256"], update.sha256);
        assert_eq!(fs::read(stage.join("previous")).unwrap(), b"previous");
        assert_eq!(fs::read(stage.join("profile/state.sqlite")).unwrap(), b"old history");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
        assert!(!stage.join("committed").exists());
        assert!(recover_pending_transaction(&stage, &root.path().join("videodock"), &profile).is_err());
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
        assert!(fs::read(root.path().join("videodock")).unwrap() == executable);
    }

    #[test]
    fn rollback_restores_previous_binary_and_rejects_symlink_installation() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        let installed = dir.path().join("videodock");
        let bundle = dir.path().join("update.tar.gz");
        fs::write(&installed, b"previous").unwrap();
        let mut elf = [0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        let update = archive(
            &bundle,
            &[("VideoDock-linux-arch-x86_64/bin/videodock", &elf)],
        );
        let backup = replace_binary(&bundle, &update, &installed, &profile).unwrap();
        recover_pending_transaction(backup.parent().unwrap(), &installed, &profile).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"previous");
        assert_eq!(fs::read(&backup).unwrap(), b"previous");
        let link = dir.path().join("linked");
        std::os::unix::fs::symlink(&installed, &link).unwrap();
        assert!(replace_binary(&bundle, &update, &link, &profile).is_err());
        assert_eq!(fs::read(&installed).unwrap(), b"previous");
    }

    #[test]
    fn startup_child() {
        let Some(path) = std::env::var_os("VIDEODOCK_TEST_STARTUP_MARKER") else {
            return;
        };
        if path != "exit" {
            fs::write(path, std::process::id().to_string()).unwrap();
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
    }

    #[test]
    fn acknowledgement_accepts_pair_only_after_exchange() {
        use std::os::fd::AsRawFd;

        let home = tempfile::tempdir().unwrap();
        let parent = home.path().join(".local/lib");
        let installed = parent.join("videodock");
        let profile = home.path().join("profile");
        fs::create_dir_all(&installed).unwrap();
        fs::create_dir(&profile).unwrap();
        for directory in [&parent, &installed, &profile] {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(installed.join("videodock"), b"old").unwrap();
        let stage = tempfile::Builder::new().prefix(".videodock-install.")
            .tempdir_in(&parent).unwrap();
        fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let candidate = stage.path().join("videodock");
        fs::create_dir(&candidate).unwrap();
        fs::set_permissions(&candidate, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(candidate.join("videodock"), b"new").unwrap();
        let directory = fs::File::open(&parent).unwrap();
        directory.try_lock().unwrap();
        let lease = crate::engine::lock_profile(&profile).unwrap();
        stage_journal_recovery(&parent);
        prepare_install_with_locks(stage.path(), &installed, &profile,
            directory.as_raw_fd(), lease.as_raw_fd()).unwrap();
        assert!(acknowledge(&installed.join("videodock"), stage.path()).is_err());
        assert!(!stage.path().join("ready").exists());
        let old = CString::new(installed.as_os_str().as_bytes()).unwrap();
        let new = CString::new(candidate.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::renameat2(libc::AT_FDCWD, old.as_ptr(), libc::AT_FDCWD,
            new.as_ptr(), libc::RENAME_EXCHANGE) }, 0);
        fs::write(installed.join("videodock"), b"changed").unwrap();
        assert!(acknowledge(&installed.join("videodock"), stage.path()).is_err());
        assert!(!stage.path().join("ready").exists());
        fs::write(installed.join("videodock"), b"new").unwrap();
        acknowledge(&installed.join("videodock"), stage.path()).unwrap();
        assert_eq!(fs::read_to_string(stage.path().join("ready")).unwrap(),
            std::process::id().to_string());
    }

    #[test]
    fn acknowledgement_requires_private_adjacent_stage_and_existing_backup() {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("videodock");
        fs::write(&executable, b"new binary").unwrap();
        let stage = tempfile::Builder::new()
            .prefix(".videodock-update-")
            .tempdir_in(dir.path())
            .unwrap();
        fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(acknowledge(&executable, stage.path()).is_err());
        fs::write(stage.path().join("previous"), b"old binary").unwrap();
        acknowledge(&executable, stage.path()).unwrap();
        assert_eq!(
            fs::read_to_string(stage.path().join("ready")).unwrap(),
            std::process::id().to_string()
        );
        assert!(acknowledge(&executable, stage.path()).is_err());
        let other = tempfile::tempdir().unwrap();
        assert!(acknowledge(&executable, other.path()).is_err());
    }

    #[test]
    fn handoff_requires_private_profile_matching_executable_and_verified_cache() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let updates = dir.path().join("updates");
        fs::create_dir(&updates).unwrap();
        fs::set_permissions(&updates, fs::Permissions::from_mode(0o700)).unwrap();
        let executable = dir.path().join("videodock");
        fs::write(&executable, b"previous").unwrap();
        let update = Update {
            version: "999.0.0".into(),
            url: "https://github.com/Nezeronxer/videodock/releases/download/v999.0.0/VideoDock-999.0.0-linux-arch-x86_64.tar.gz".into(),
            sha256: format!("{:x}", Sha256::digest(b"fixture")),
            bytes: 7,
        };
        let archive = super::super::cache_path(dir.path(), "999.0.0").unwrap();
        fs::write(&archive, b"fixture").unwrap();
        let handoff = Handoff {
            current: executable.clone(),
            profile: dir.path().to_owned(),
            update,
            parent: std::process::id(),
        };
        let path = updates.join("handoff.json");
        fs::write(&path, serde_json::to_vec(&handoff).unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            read_handoff(&path, &executable).unwrap().parent,
            std::process::id()
        );
        assert!(read_handoff(&path, &dir.path().join("other")).is_err());
        fs::write(&archive, b"corrupt").unwrap();
        assert!(read_handoff(&path, &executable).is_err());
    }

    #[test]
    fn automatic_update_only_targets_user_owned_arch_installation() {
        let home = tempfile::tempdir().unwrap();
        let install = home.path().join(".local/lib/videodock");
        fs::create_dir_all(&install).unwrap();
        fs::set_permissions(&install, fs::Permissions::from_mode(0o700)).unwrap();
        let executable = install.join("videodock");
        fs::write(&executable, b"fixture").unwrap();
        assert!(eligible_installation(
            &executable,
            home.path(),
            false,
            true
        ));
        assert!(!eligible_installation(
            &executable,
            home.path(),
            true,
            true
        ));
        assert!(!eligible_installation(
            &executable,
            home.path(),
            false,
            false
        ));
        assert!(!eligible_installation(
            &home.path().join("other"),
            home.path(),
            false,
            true
        ));
        fs::set_permissions(&install, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(!eligible_installation(
            &executable,
            home.path(),
            false,
            true
        ));
    }

    #[test]
    fn automatic_installation_requires_an_independent_verified_launch_command() {
        let home = tempfile::tempdir().unwrap();
        let install = home.path().join(".local/lib/videodock");
        fs::create_dir_all(&install).unwrap();
        fs::set_permissions(&install, fs::Permissions::from_mode(0o700)).unwrap();
        let executable = install.join("videodock");
        fs::write(&executable, b"existing executable").unwrap();
        assert!(!supported_installation(&executable, home.path(), false, true));
        let bundled = install.join("videodock-recover");
        fs::copy("/usr/bin/true", &bundled).unwrap();
        fs::set_permissions(&bundled, fs::Permissions::from_mode(0o755)).unwrap();
        let lib = install.parent().unwrap();
        let root = lib.join("videodock-recovery");
        let version = root.join(file_sha256(&bundled).unwrap());
        fs::create_dir_all(&version).unwrap();
        for dir in [&root, &version] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let helper = version.join("videodock-recover");
        fs::copy(&bundled, &helper).unwrap();
        assert!(!supported_installation(&executable, home.path(), false, true));
        let entry = home.path().join(".local/bin/videodock");
        fs::create_dir(entry.parent().unwrap()).unwrap();
        fs::copy(&bundled, &entry).unwrap();
        assert!(supported_installation(&executable, home.path(), false, true));
        fs::write(&entry, b"unrelated command").unwrap();
        assert!(!supported_installation(&executable, home.path(), false, true));
        fs::remove_file(&entry).unwrap();
        std::os::unix::fs::symlink(&helper, &entry).unwrap();
        assert!(!supported_installation(&executable, home.path(), false, true));
        assert_eq!(fs::read(executable).unwrap(), b"existing executable");
    }

    #[test]
    fn startup_confirmation_requires_live_child_and_matching_pid() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ready");
        let start = |value: &std::ffi::OsStr| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "updater::linux::tests::startup_child"])
                .env("VIDEODOCK_TEST_STARTUP_MARKER", value)
                .spawn()
                .unwrap()
        };
        let mut child = start(marker.as_os_str());
        let result = wait_for_startup(&mut child, &marker, std::time::Duration::from_secs(3));
        child.kill().unwrap();
        child.wait().unwrap();
        result.unwrap();

        fs::write(&marker, b"1").unwrap();
        let mut child = start(std::ffi::OsStr::new("exit"));
        assert!(wait_for_startup(&mut child, &marker, std::time::Duration::from_secs(3)).is_err());
        let _ = child.wait();
    }

    #[test]
    fn failed_new_process_restores_installed_executable() {
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("videodock");
        let bundle = dir.path().join("update.tar.gz");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(profile.join("state.sqlite"), b"history").unwrap();
        fs::write(&installed, b"previous").unwrap();
        let executable = fs::read("/usr/bin/false").unwrap();
        let update = archive(
            &bundle,
            &[("VideoDock-linux-arch-x86_64/bin/videodock", &executable)],
        );
        fs::create_dir(profile.join("updates")).unwrap();
        fs::copy(&bundle, super::super::cache_path(&profile, &update.version).unwrap()).unwrap();
        let mut ready = serde_json::to_value(&update).unwrap();
        ready["status"] = serde_json::json!("ready");
        ready["url"] = serde_json::json!("https://github.com/Nezeronxer/videodock/releases/download/v999.0.0/VideoDock-999.0.0-linux-arch-x86_64.tar.gz");
        assert!(super::super::cached(&profile, &ready).is_some());
        let error = replace_and_start(
            &bundle,
            &update,
            &installed,
            &profile,
            std::time::Duration::from_secs(3),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("завершилось при запуске"), "{error:#}");
        assert_eq!(fs::read(&installed).unwrap(), b"previous");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
        recover_discovered_transaction(&installed, &profile)
            .expect("completed rollback must remain discoverable and repeatable");
        assert_eq!(fs::read(&installed).unwrap(), b"previous");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
        assert!(super::super::cached(&profile, &ready).is_none());
        assert!(super::super::rejected(&profile, &update).unwrap());
        let mut next = update.clone();
        next.sha256 = "ab".repeat(32);
        assert!(!super::super::rejected(&profile, &next).unwrap());
    }

    #[test]
    fn failed_new_process_preserves_changed_profile_and_recoverable_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("videodock");
        let bundle = dir.path().join("update.tar.gz");
        let profile = dir.path().join("profile");
        let browser = profile.join("browser");
        fs::create_dir_all(&browser).unwrap();
        fs::write(profile.join("state.sqlite"), b"original history").unwrap();
        fs::write(profile.join("secrets.json"), b"original secrets").unwrap();
        fs::write(browser.join("cookies"), b"original cookies").unwrap();
        fs::write(&installed, b"previous").unwrap();
        let source = dir.path().join("crash.c");
        let binary = dir.path().join("crash");
        fs::write(
            &source,
            r#"
#include <stdio.h>
#include <stdlib.h>
int main(void) {
    const char *profile = getenv("VIDEODOCK_DATA_DIR");
    char path[4096];
    const char *files[] = {"state.sqlite", "secrets.json", "browser/cookies"};
    for (int i = 0; i < 3; i++) {
        if (snprintf(path, sizeof(path), "%s/%s", profile, files[i]) >= sizeof(path)) return 2;
        FILE *f = fopen(path, "w");
        if (!f) return 3;
        fputs("migrated", f);
        fclose(f);
    }
    return 1;
}
"#,
        )
        .unwrap();
        assert!(
            std::process::Command::new("cc")
                .args(["-o"])
                .arg(&binary)
                .arg(&source)
                .status()
                .unwrap()
                .success()
        );
        let executable = fs::read(binary).unwrap();
        let update = archive(
            &bundle,
            &[("VideoDock-linux-arch-x86_64/bin/videodock", &executable)],
        );
        assert!(
            replace_and_start(
                &bundle,
                &update,
                &installed,
                &profile,
                std::time::Duration::from_secs(3)
            )
            .is_err()
        );
        assert!(fs::read(&installed).unwrap() == executable, "candidate was replaced");
        assert_eq!(
            fs::read(profile.join("state.sqlite")).unwrap(),
            b"migrated"
        );
        assert_eq!(
            fs::read(profile.join("secrets.json")).unwrap(),
            b"migrated"
        );
        assert_eq!(
            fs::read(browser.join("cookies")).unwrap(),
            b"migrated"
        );
        let stage = fs::read_dir(dir.path()).unwrap().map(|entry| entry.unwrap().path())
            .find(|path| path.file_name().unwrap().as_encoded_bytes().starts_with(b".videodock-update-")).unwrap();
        assert_eq!(fs::read(stage.join("previous")).unwrap(), b"previous");
        assert_eq!(fs::read(stage.join("profile/state.sqlite")).unwrap(), b"original history");
        let snapshots = || fs::read_dir(&stage).unwrap().map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name().unwrap().as_encoded_bytes().starts_with(b"preserved-profile-"))
            .collect::<Vec<_>>();
        let saved = snapshots();
        assert_eq!(saved.len(), 1, "one changed profile must be preserved");
        assert_eq!(fs::read(saved[0].join("profile/state.sqlite")).unwrap(), b"migrated");
        assert_eq!(fs::read(saved[0].join("profile/secrets.json")).unwrap(), b"migrated");
        assert_eq!(fs::read(saved[0].join("profile/browser/cookies")).unwrap(), b"migrated");
        assert!(recover_discovered_transaction(&installed, &profile).is_err());
        assert_eq!(snapshots().len(), 1, "retry must not duplicate the same profile");
        fs::write(profile.join("state.sqlite"), b"later history").unwrap();
        assert!(recover_discovered_transaction(&installed, &profile).is_err());
        let saved = snapshots();
        assert_eq!(saved.len(), 2, "later changes need a separate snapshot");
        let histories = saved.iter().map(|path| fs::read(path.join("profile/state.sqlite")).unwrap()).collect::<Vec<_>>();
        assert!(histories.contains(&b"migrated".to_vec()));
        assert!(histories.contains(&b"later history".to_vec()));
        assert!(fs::read(&installed).unwrap() == executable, "candidate changed during recovery");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"later history");
    }

    #[test]
    fn profile_preparation_failure_keeps_new_binary_and_old_backup() {
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("videodock");
        let bundle = dir.path().join("update.tar.gz");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(profile.join("state.sqlite"), b"old history").unwrap();
        fs::write(profile.join("secrets.json"), b"old secrets").unwrap();
        fs::write(&installed, b"previous").unwrap();
        let source = dir.path().join("candidate.c");
        let binary = dir.path().join("candidate");
        fs::write(&source, r#"
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
int main(void) {
    char path[4096];
    const char *profile = getenv("VIDEODOCK_DATA_DIR");
    if (!profile || snprintf(path, sizeof(path), "%s/secrets.json", profile) >= sizeof(path)) return 2;
    if (unlink(path) || symlink("state.sqlite", path)) return 3;
    return 1;
}
"#).unwrap();
        assert!(std::process::Command::new("cc").arg("-o").arg(&binary).arg(&source).status().unwrap().success());
        let executable = fs::read(binary).unwrap();
        let update = archive(&bundle, &[("VideoDock-linux-arch-x86_64/bin/videodock", &executable)]);
        assert!(replace_and_start(&bundle, &update, &installed, &profile, std::time::Duration::from_secs(3)).is_err());
        assert!(fs::read(&installed).unwrap() == executable, "new binary was replaced");
        let stage = fs::read_dir(dir.path()).unwrap().map(|entry| entry.unwrap().path())
            .find(|path| path.file_name().unwrap().as_encoded_bytes().starts_with(b".videodock-update-")).unwrap();
        assert_eq!(fs::read(stage.join("previous")).unwrap(), b"previous");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"old history");
    }

    #[test]
    fn rollback_keeps_binary_and_snapshot_when_another_process_owns_profile() {
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("videodock");
        let bundle = dir.path().join("update.tar.gz");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(profile.join("state.sqlite"), b"original history").unwrap();
        fs::write(&installed, b"previous").unwrap();
        let source = dir.path().join("contended.c");
        let binary = dir.path().join("contended");
        fs::write(
            &source,
            r#"
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
int main(void) {
    char started[4096], contended[4096], database[4096];
    const char *profile = getenv("VIDEODOCK_DATA_DIR");
    if (!profile) return 2;
    if (snprintf(started, sizeof(started), "%s/started", profile) >= sizeof(started) ||
        snprintf(contended, sizeof(contended), "%s/contended", profile) >= sizeof(contended) ||
        snprintf(database, sizeof(database), "%s/state.sqlite", profile) >= sizeof(database)) return 2;
    FILE *f = fopen(database, "w");
    if (!f) return 3;
    fputs("migrated history", f);
    fclose(f);
    f = fopen(started, "w");
    if (!f) return 3;
    fclose(f);
    for (int i = 0; i < 500 && access(contended, F_OK); i++) usleep(10000);
    return 1;
}
"#,
        )
        .unwrap();
        assert!(std::process::Command::new("cc")
            .arg("-o")
            .arg(&binary)
            .arg(&source)
            .status()
            .unwrap()
            .success());
        let executable = fs::read(binary).unwrap();
        let update = archive(
            &bundle,
            &[("VideoDock-linux-arch-x86_64/bin/videodock", &executable)],
        );
        let (release, held) = std::sync::mpsc::channel();
        let competing_profile = profile.clone();
        let competitor = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !competing_profile.join("started").exists() {
                assert!(std::time::Instant::now() < deadline, "candidate did not start");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let _lease = crate::engine::lock_profile(&competing_profile).unwrap();
            fs::write(competing_profile.join("contended"), b"").unwrap();
            let _ = held.recv_timeout(std::time::Duration::from_secs(10));
        });
        let result = replace_and_start(
            &bundle,
            &update,
            &installed,
            &profile,
            std::time::Duration::from_secs(5),
        );
        let installed_bytes = fs::read(&installed).unwrap();
        let history = fs::read(profile.join("state.sqlite")).unwrap();
        release.send(()).unwrap();
        competitor.join().unwrap();
        assert!(result.is_err());
        assert_eq!(history, b"migrated history");
        assert!(
            installed_bytes == executable,
            "rollback replaced the binary before it could restore the locked profile"
        );
        let stage = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.file_name().unwrap().as_encoded_bytes().starts_with(b".videodock-update-"))
            .unwrap();
        assert_eq!(fs::read(stage.join("previous")).unwrap(), b"previous");
        assert_eq!(fs::read(stage.join("profile/state.sqlite")).unwrap(), b"original history");
    }

    #[test]
    fn update_does_not_replace_binary_when_profile_is_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("videodock");
        let bundle = dir.path().join("update.tar.gz");
        let profile = dir.path().join("profile");
        fs::create_dir(&profile).unwrap();
        fs::write(&installed, b"previous").unwrap();
        let executable = fs::read("/usr/bin/false").unwrap();
        let update = archive(
            &bundle,
            &[("VideoDock-linux-arch-x86_64/bin/videodock", &executable)],
        );
        let _lease = crate::engine::lock_profile(&profile).unwrap();
        assert!(
            replace_and_start(
                &bundle,
                &update,
                &installed,
                &profile,
                std::time::Duration::from_secs(3)
            )
            .is_err()
        );
        assert_eq!(fs::read(installed).unwrap(), b"previous");
    }
}
