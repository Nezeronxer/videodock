//! Signed, same-volume bundle replacement with a startup-confirmed rollback.
use super::{Update, verify_file};
mod recovery;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs,
    io::{Read, Write},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const STAGE_PREFIX: &str = ".videodock-update-";
const ACK_ENV: &str = "VIDEODOCK_UPDATE_STAGE";
// Legacy bundles and native QA use the original pinned leaf.
const LEGACY_SIGNATURE_REQUIREMENT: &str = r#"=identifier "com.nezeronxer.videodock" and certificate leaf = H"3ffd8c9fcb44cd392aa2e22f98db38e1b4256a3c""#;
const PROFILE_FILES: [&str; 4] = [
    "state.sqlite",
    "state.sqlite-wal",
    "state.sqlite-shm",
    "secrets.json",
];
#[derive(Serialize, Deserialize)]
struct Handoff {
    current: PathBuf,
    profile: PathBuf,
    update: Update,
    parent: u32,
}
#[derive(Serialize, Deserialize)]
struct ProfileSnapshot {
    files: [bool; PROFILE_FILES.len()],
    browser: bool,
    staging: bool,
    staging_complete: bool,
    profile_complete: bool,
    sha256: String,
}
fn output(command: &mut Command) -> Result<String> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .context("Нет вывода проверки")?
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 16 * 1024 * 1024 {
        let _ = child.kill();
        let _ = child.wait();
        anyhow::bail!("Слишком большой вывод проверки обновления");
    }
    ensure!(
        child.wait()?.success(),
        "Не пройдена системная проверка обновления"
    );
    Ok(String::from_utf8(bytes)?)
}
fn bundle() -> Result<PathBuf> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let app = executable
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .context("Приложение запущено вне .app")?;
    ensure!(
        app.extension().is_some_and(|s| s == "app")
            && executable == app.join("Contents/MacOS/VideoDock"),
        "Неизвестный пакет приложения"
    );
    Ok(app.to_owned())
}
fn plist(app: &Path, key: &str) -> Result<String> {
    Ok(output(
        Command::new("/usr/bin/plutil")
            .args(["-extract", key, "raw", "-o", "-"])
            .arg(app.join("Contents/Info.plist")),
    )?
    .trim()
    .into())
}
fn verify_bundle(app: &Path, expected: &str) -> Result<()> {
    let requirement = match option_env!("VIDEODOCK_MACOS_TEAM_ID").filter(|team| !team.is_empty()) {
        None => LEGACY_SIGNATURE_REQUIREMENT.to_owned(),
        Some(team) => {
            ensure!(
                team.len() == 10
                    && team
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()),
                "Неверный идентификатор команды Apple"
            );
            format!(
                r#"=identifier "com.nezeronxer.videodock" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] and certificate leaf[field.1.2.840.113635.100.6.1.13] and certificate leaf[subject.OU] = "{team}""#
            )
        }
    };
    output(
        Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict", "-R"])
            .arg(requirement)
            .arg(app),
    )
    .context("Не совпала подпись VideoDock или сертификат издателя")?;
    ensure!(
        plist(app, "CFBundleIdentifier")? == "com.nezeronxer.videodock"
            && plist(app, "CFBundleExecutable")? == "VideoDock"
            && plist(app, "CFBundleShortVersionString")? == expected,
        "Пакет или версия обновления не совпали"
    );
    let cpu_type = if cfg!(target_arch = "aarch64") {
        0x0100_000c
    } else {
        0x0100_0007
    };
    verify_executable_architecture(&app.join("Contents/MacOS/VideoDock"), cpu_type)
}
fn verify_executable_architecture(executable: &Path, cpu_type: u32) -> Result<()> {
    // Release packages contain a thin, little-endian Mach-O executable.
    let mut header = [0; 32];
    fs::File::open(executable)?.read_exact(&mut header)?;
    ensure!(
        header[..4] == 0xfeed_facfu32.to_le_bytes()
            && header[4..8] == cpu_type.to_le_bytes()
            && header[12..16] == 2u32.to_le_bytes(),
        "Архитектура приложения не совпала"
    );
    Ok(())
}
fn valid_member(member: &str) -> bool {
    let path = Path::new(member);
    let mut components = path.components();
    matches!(components.next(), Some(Component::Normal(root)) if root == "VideoDock.app" || root == "__MACOSX")
        && components.all(|part| matches!(part, Component::Normal(_)))
        && !member.contains(['\\', '\r', '\n'])
        && !member.split('/').any(|part| part == ".." || part == ".")
}
fn validate_tree(path: &Path, root: &Path, count: &mut usize, bytes: &mut u64) -> Result<()> {
    *count += 1;
    ensure!(*count <= 100_000, "Слишком много файлов в обновлении");
    let info = fs::symlink_metadata(path)?;
    if info.file_type().is_symlink() {
        ensure!(
            path.canonicalize()?.starts_with(root),
            "Ссылка выходит за пределы пакета"
        );
    } else if info.is_dir() {
        for entry in fs::read_dir(path)? {
            validate_tree(&entry?.path(), root, count, bytes)?;
        }
    } else {
        ensure!(
            info.is_file() && info.nlink() == 1,
            "Недопустимый тип файла обновления"
        );
        *bytes = bytes
            .checked_add(info.len())
            .context("Размер пакета переполнен")?;
        ensure!(
            *bytes <= 3 * 1024 * 1024 * 1024,
            "Распакованный пакет слишком велик"
        );
    }
    Ok(())
}
fn private_stage(path: &Path) -> Result<()> {
    let info = fs::symlink_metadata(path)?;
    ensure!(
        path.is_absolute()
            && path.canonicalize()? == path
            && info.is_dir()
            && info.mode() & 0o777 == 0o700
            && info.uid() == unsafe { libc::geteuid() }
            && path
                .file_name()
                .is_some_and(|s| s.to_string_lossy().starts_with(STAGE_PREFIX)),
        "Небезопасная папка обновления"
    );
    Ok(())
}
fn read_handoff(stage: &Path) -> Result<Handoff> {
    private_stage(stage)?;
    let path = stage.join("handoff.json");
    let info = fs::symlink_metadata(&path)?;
    ensure!(
        info.is_file() && !info.file_type().is_symlink() && info.len() < 65536,
        "Некорректный журнал обновления"
    );
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
pub(super) fn automatic_updates_supported() -> bool {
    cfg!(target_os = "macos") && bundle().is_ok_and(|app| !app.starts_with("/Volumes")
        && app.file_name().is_some_and(|name| name != "Recovery.app")
        && !app.components().any(|part| part.as_os_str() == "AppTranslocation"))
}
pub fn install_on_exit(archive: &Path, update: &Update, profile: &Path) -> Result<()> {
    ensure!(automatic_updates_supported(), "Для обновления нужно установленное приложение macOS");
    stage_and_handoff(&bundle()?, archive, update, profile, std::process::id())
}
fn stage_and_handoff(
    current: &Path,
    archive: &Path,
    update: &Update,
    profile: &Path,
    parent: u32,
) -> Result<()> {
    verify_file(archive, update)?;
    let current = current.canonicalize()?;
    let profile = profile.canonicalize()?;
    ensure!(
        !profile.starts_with(&current),
        "Профиль должен находиться вне приложения"
    );
    verify_bundle(&current, &plist(&current, "CFBundleShortVersionString")?)?;
    let stage = tempfile::Builder::new()
        .prefix(STAGE_PREFIX)
        .tempdir_in(current.parent().context("Нет папки установки")?)?;
    fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700))?;
    // Preflight expanded size before extraction; libarchive also refuses traversal via links.
    let listing = output(Command::new("/usr/bin/zipinfo").arg("-l").arg(archive))?;
    let summary = listing.lines().last().context("Пустой ZIP")?;
    let fields: Vec<_> = summary.split_whitespace().collect();
    ensure!(
        fields.len() >= 4
            && fields[1].starts_with("file")
            && fields[3] == "bytes"
            && fields[0].parse::<usize>()? <= 100_000
            && fields[2].parse::<u64>()? <= 3 * 1024 * 1024 * 1024,
        "Недопустимый размер ZIP"
    );
    let names = output(Command::new("/usr/bin/tar").arg("-tf").arg(archive))?;
    ensure!(
        !names.is_empty() && names.lines().all(valid_member),
        "Недопустимый путь в ZIP"
    );
    output(
        Command::new("/usr/bin/tar")
            .args(["-xf"])
            .arg(archive)
            .arg("-C")
            .arg(stage.path())
            .arg("--no-same-owner"),
    )?;
    let candidate = stage.path().join("VideoDock.app");
    ensure!(
        fs::symlink_metadata(&candidate)?.is_dir(),
        "Пакет приложения отсутствует"
    );
    validate_tree(&candidate, &candidate, &mut 0, &mut 0)?;
    if stage.path().join("__MACOSX").exists() {
        validate_tree(
            &stage.path().join("__MACOSX"),
            &stage.path().join("__MACOSX"),
            &mut 0,
            &mut 0,
        )?;
    }
    verify_bundle(&candidate, &update.version)?;
    let handoff = Handoff {
        current: current.clone(),
        profile,
        update: update.clone(),
        parent,
    };
    fs::write(
        stage.path().join("handoff.json"),
        serde_json::to_vec(&handoff)?,
    )?;
    // Keep recovery files if spawning the helper fails; never remove the verified cache.
    let stage = stage.keep();
    let log = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(stage.join("update.log"))?;
    let mut command = Command::new(current.join("Contents/MacOS/VideoDock"));
    command
        .arg("--apply-macos-update")
        .arg(&stage)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
        .spawn()
        .context("Не удалось запустить установку обновления")?;
    Ok(())
}
fn alive(pid: u32) -> bool {
    unsafe {
        libc::kill(pid as libc::pid_t, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}
fn transient_browser_artifact(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        matches!(
            name.to_str(),
            Some(
                "SingletonLock"
                    | "SingletonSocket"
                    | "SingletonCookie"
                    | "DevToolsActivePort"
                    | "LOCK"
            )
        )
    })
}
fn copy_browser(
    source: &Path,
    destination: &Path,
    root: &Path,
    count: &mut usize,
    bytes: &mut u64,
    depth: usize,
    browser: bool,
) -> Result<()> {
    if browser && transient_browser_artifact(source) {
        return Ok(());
    }
    *count += 1;
    ensure!(
        *count <= 100_000 && depth <= 128,
        "Слишком большой каталог профиля"
    );
    let info = fs::symlink_metadata(source)?;
    ensure!(
        info.uid() == unsafe { libc::geteuid() },
        "Каталог профиля принадлежит другому пользователю"
    );
    if info.file_type().is_symlink() {
        let target = source.canonicalize()?;
        ensure!(
            target.starts_with(root),
            "Ссылка выходит за пределы каталога профиля"
        );
        // Relative links still resolve inside the snapshot when the install volume differs.
        let mut relative = PathBuf::new();
        for _ in source
            .parent()
            .context("Нет папки ссылки")?
            .strip_prefix(root)?
            .components()
        {
            relative.push("..");
        }
        relative.push(target.strip_prefix(root)?);
        if relative.as_os_str().is_empty() {
            relative.push(".");
        }
        std::os::unix::fs::symlink(relative, destination)?;
    } else if info.is_dir() {
        fs::create_dir(destination)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_browser(
                &entry.path(),
                &destination.join(entry.file_name()),
                root,
                count,
                bytes,
                depth + 1,
                browser,
            )?;
        }
        fs::set_permissions(destination, info.permissions())?;
    } else {
        ensure!(
            info.is_file(),
            "Неизвестный специальный файл каталога профиля"
        );
        *bytes = bytes
            .checked_add(info.len())
            .context("Размер профиля переполнен")?;
        ensure!(
            *bytes <= 16 * 1024 * 1024 * 1024,
            "Каталог профиля превышает 16 GiB"
        );
        fs::copy(source, destination)?;
    }
    Ok(())
}
pub(super) fn snapshot_digest(root: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;

    fn visit(root: &Path, path: &Path, digest: &mut Sha256, count: &mut usize, depth: usize, buffer: &mut [u8]) -> Result<()> {
        *count += 1;
        ensure!(*count <= 100_005 && depth <= 130, "Слишком большой снимок профиля");
        let info = fs::symlink_metadata(path)?;
        ensure!(info.uid() == unsafe { libc::geteuid() }, "Чужой файл снимка профиля");
        let relative = path.strip_prefix(root)?.as_os_str().as_bytes();
        digest.update((relative.len() as u64).to_le_bytes());
        digest.update(relative);
        digest.update((info.mode() & 0o7777).to_le_bytes());
        if info.file_type().is_symlink() {
            digest.update(b"L");
            let target = fs::read_link(path)?;
            let target = target.as_os_str().as_bytes();
            digest.update((target.len() as u64).to_le_bytes());
            digest.update(target);
        } else if info.is_dir() {
            digest.update(b"D");
            let mut entries = fs::read_dir(path)?.collect::<std::io::Result<Vec<_>>>()?;
            entries.sort_by(|a, b| a.file_name().as_bytes().cmp(b.file_name().as_bytes()));
            for entry in entries {
                visit(root, &entry.path(), digest, count, depth + 1, buffer)?;
            }
        } else {
            ensure!(info.is_file(), "Неизвестный файл снимка профиля");
            digest.update(b"F");
            digest.update(info.len().to_le_bytes());
            let mut file = fs::File::open(path)?;
            let mut total = 0u64;
            loop {
                let size = file.read(buffer)?;
                if size == 0 { break; }
                total = total.checked_add(size as u64).context("Размер снимка переполнен")?;
                digest.update(&buffer[..size]);
            }
            ensure!(total == info.len(), "Файл снимка изменился при проверке");
        }
        Ok(())
    }

    let mut digest = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    visit(root, root, &mut digest, &mut 0, 0, &mut buffer)?;
    Ok(format!("{:x}", digest.finalize()))
}
fn sync_snapshot(path: &Path) -> Result<()> {
    let info = fs::symlink_metadata(path)?;
    if info.file_type().is_symlink() {
        return Ok(());
    }
    if info.is_dir() {
        for entry in fs::read_dir(path)? {
            sync_snapshot(&entry?.path())?;
        }
    } else {
        ensure!(info.is_file(), "Неизвестный файл снимка профиля");
    }
    fs::File::open(path)?.sync_all()?;
    Ok(())
}
#[cfg(target_os = "linux")]
pub(super) fn export_install_tree(source: &Path, destination: &Path) -> Result<()> {
    copy_browser(source, destination, source, &mut 0, &mut 0, 0, false)?;
    sync_snapshot(destination)
}
pub(super) fn snapshot_profile(stage: &Path, profile: &Path) -> Result<()> {
    ensure!(!stage.canonicalize()?.starts_with(profile.canonicalize()?),
        "Каталог снимка находится внутри профиля");
    fs::create_dir(stage.join("profile"))?;
    let mut manifest = ProfileSnapshot {
        files: [false; PROFILE_FILES.len()],
        browser: false,
        staging: false,
        staging_complete: true,
        profile_complete: true,
        sha256: String::new(),
    };
    for (index, name) in PROFILE_FILES.into_iter().enumerate() {
        let source = profile.join(name);
        match fs::symlink_metadata(&source) {
            Ok(info) => {
                ensure!(
                    info.is_file()
                        && !info.file_type().is_symlink()
                        && info.uid() == unsafe { libc::geteuid() },
                    "Небезопасный файл профиля"
                );
                fs::copy(source, stage.join("profile").join(name))?;
                manifest.files[index] = true;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    for (name, present) in [("browser", &mut manifest.browser), ("staging", &mut manifest.staging)] {
        let source = profile.join(name);
        match fs::symlink_metadata(&source) {
            Ok(info) => {
                ensure!(
                    info.is_dir() && !info.file_type().is_symlink(),
                    "Небезопасная папка профиля"
                );
                copy_browser(
                    &source,
                    &stage.join("profile").join(name),
                    &source,
                    &mut 0,
                    &mut 0,
                    0,
                    name == "browser",
                )?;
                *present = true;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    let mut count = 0;
    let mut bytes = 0;
    for entry in fs::read_dir(profile)? {
        let entry = entry?;
        let name = entry.file_name();
        if PROFILE_FILES.iter().any(|known| name == *known)
            || ["browser", "staging", "state.lock", "updates"].iter().any(|known| name == *known)
        {
            continue;
        }
        copy_browser(&entry.path(), &stage.join("profile").join(&name), profile,
            &mut count, &mut bytes, 0, false)?;
    }
    manifest.sha256 = snapshot_digest(&stage.join("profile"))?;
    let mut manifest_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(stage.join("profile-manifest.json"))?;
    serde_json::to_writer(&mut manifest_file, &manifest)?;
    manifest_file.sync_all()?;
    #[cfg(target_os = "linux")]
    {
        sync_snapshot(&stage.join("profile"))?;
        fs::File::open(stage)?.sync_all()?;
    }
    Ok(())
}
fn profile_entry_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}
fn validated_profile_snapshot(stage: &Path) -> Result<ProfileSnapshot> {
    let manifest_path = stage.join("profile-manifest.json");
    let manifest_info = fs::symlink_metadata(&manifest_path)?;
    ensure!(
        manifest_info.is_file()
            && !manifest_info.file_type().is_symlink()
            && manifest_info.uid() == unsafe { libc::geteuid() }
            && manifest_info.len() <= 4096,
        "Небезопасное описание снимка профиля"
    );
    let manifest: ProfileSnapshot = serde_json::from_slice(&fs::read(manifest_path)?)?;
    ensure!(manifest.staging_complete, "Снимок частичных загрузок неполон");
    ensure!(manifest.profile_complete, "Снимок дополнительных файлов профиля неполон");
    let snapshot = stage.join("profile");
    let snapshot_info = fs::symlink_metadata(&snapshot)?;
    ensure!(
        snapshot_info.is_dir()
            && !snapshot_info.file_type().is_symlink()
            && snapshot_info.uid() == unsafe { libc::geteuid() },
        "Небезопасный снимок профиля"
    );
    for (index, name) in PROFILE_FILES.into_iter().enumerate() {
        let entry = snapshot.join(name);
        match fs::symlink_metadata(entry) {
            Ok(info) => ensure!(
                manifest.files[index]
                    && info.is_file()
                    && !info.file_type().is_symlink()
                    && info.uid() == unsafe { libc::geteuid() },
                "Снимок профиля неполон или повреждён"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && !manifest.files[index] => {}
            Err(error) => return Err(error).context("Снимок профиля неполон"),
        }
    }
    for (name, present) in [("browser", manifest.browser), ("staging", manifest.staging)] {
        match fs::symlink_metadata(snapshot.join(name)) {
            Ok(info) => ensure!(
                present
                    && info.is_dir()
                    && !info.file_type().is_symlink()
                    && info.uid() == unsafe { libc::geteuid() },
                "Снимок каталога профиля неполон или повреждён"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && !present => {}
            Err(error) => return Err(error).context("Снимок каталога профиля неполон"),
        }
    }
    ensure!(
        snapshot_digest(&snapshot)? == manifest.sha256,
        "Снимок профиля повреждён"
    );
    Ok(manifest)
}
#[cfg(target_os = "linux")]
pub(super) fn export_profile_snapshot(stage: &Path, destination: &Path) -> Result<()> {
    let snapshot = validated_profile_snapshot(stage)?;
    fs::create_dir(destination)?;
    fs::set_permissions(destination, fs::Permissions::from_mode(0o700))?;
    for (index, name) in PROFILE_FILES.into_iter().enumerate() {
        if snapshot.files[index] {
            fs::copy(stage.join("profile").join(name), destination.join(name))?;
        }
    }
    for (name, present) in [("browser", snapshot.browser), ("staging", snapshot.staging)] {
        if present {
            let source = stage.join("profile").join(name);
            copy_browser(&source, &destination.join(name), &source, &mut 0, &mut 0, 0, name == "browser")?;
        }
    }
    let source_root = stage.join("profile");
    let mut count = 0;
    let mut bytes = 0;
    for entry in fs::read_dir(&source_root)? {
        let entry = entry?;
        let name = entry.file_name();
        if PROFILE_FILES.iter().any(|known| name == *known)
            || ["browser", "staging"].iter().any(|known| name == *known)
        {
            continue;
        }
        copy_browser(&entry.path(), &destination.join(&name), &source_root,
            &mut count, &mut bytes, 0, false)?;
    }
    sync_snapshot(destination)?;
    Ok(())
}
pub(super) fn profile_matches_snapshot(stage: &Path, profile: &Path) -> Result<bool> {
    let original = validated_profile_snapshot(stage)?;
    let temporary = tempfile::Builder::new().prefix(".comparison-").tempdir_in(stage)?;
    snapshot_profile(temporary.path(), profile)?;
    let current = validated_profile_snapshot(temporary.path())?;
    Ok(original.sha256 == current.sha256)
}
#[cfg(test)]
fn prepare_profile_restore(stage: &Path, profile: &Path) -> Result<PathBuf> {
    validated_profile_snapshot(stage)?;
    // Keep migrated browser data on its own filesystem; never traverse download paths.
    let recovery = tempfile::Builder::new()
        .prefix(".videodock-profile-recovery-")
        .tempdir_in(profile)?;
    fs::set_permissions(recovery.path(), fs::Permissions::from_mode(0o700))?;
    let recovery = recovery.keep();
    let browser = stage.join("profile/browser");
    if browser.exists() {
        copy_browser(
            &browser,
            &recovery.join("restored-browser"),
            &browser,
            &mut 0,
            &mut 0,
            0,
            true,
        )?;
    }
    for name in PROFILE_FILES {
        let destination = profile.join(name);
        let source = stage.join("profile").join(name);
        if source.exists() {
            fs::copy(source, recovery.join(name))?;
            if profile_entry_exists(&destination)? {
                let info = fs::symlink_metadata(&destination)?;
                ensure!(
                    info.is_file() && info.uid() == unsafe { libc::geteuid() },
                    "Небезопасный файл профиля"
                );
                fs::copy(&destination, recovery.join(format!("migrated-{name}")))?;
            }
        }
    }
    Ok(recovery)
}
#[cfg(test)]
fn finish_profile_restore(stage: &Path, profile: &Path, recovery: &Path) -> Result<()> {
    let browser = stage.join("profile/browser");
    if profile_entry_exists(&profile.join("browser"))? {
        fs::rename(profile.join("browser"), recovery.join("migrated-browser"))?;
    }
    if browser.exists()
        && let Err(error) = fs::rename(recovery.join("restored-browser"), profile.join("browser"))
    {
        if recovery.join("migrated-browser").exists() {
            fs::rename(recovery.join("migrated-browser"), profile.join("browser"))?;
        }
        return Err(error.into());
    }
    for name in PROFILE_FILES {
        let destination = profile.join(name);
        let source = stage.join("profile").join(name);
        if source.exists() {
            fs::rename(recovery.join(name), destination)?;
        } else if profile_entry_exists(&destination)? {
            fs::rename(destination, recovery.join(format!("migrated-{name}")))?;
        }
    }
    Ok(())
}
#[cfg(test)]
fn restore_profile(stage: &Path, profile: &Path) -> Result<()> {
    let recovery = prepare_profile_restore(stage, profile)?;
    finish_profile_restore(stage, profile, &recovery)
}
fn exchange_bundles(first: &Path, second: &Path) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let first = std::ffi::CString::new(first.as_os_str().as_bytes())?;
    let second = std::ffi::CString::new(second.as_os_str().as_bytes())?;
    #[cfg(target_os = "macos")]
    let result = unsafe { libc::renamex_np(first.as_ptr(), second.as_ptr(), libc::RENAME_SWAP) };
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(libc::AT_FDCWD, first.as_ptr(), libc::AT_FDCWD, second.as_ptr(), libc::RENAME_EXCHANGE)
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    anyhow::bail!("Атомарная замена пакетов не поддерживается");
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if result != 0 {
        return Err(std::io::Error::last_os_error()).context("Не удалось атомарно заменить приложение");
    }
    Ok(())
}
fn rollback(stage: &Path, current: &Path, profile: &Path) -> Result<()> {
    let _profile_lease = crate::engine::lock_profile(profile)
        .context("Профиль занят; приложение и резервная копия не изменены")?;
    let candidate = stage.join("VideoDock.app");
    ensure!(!profile_entry_exists(&candidate)?, "Путь резервного пакета уже занят");
    ensure!(
        profile_matches_snapshot(stage, profile)?,
        "Профиль изменился; автоматический откат остановлен, текущие данные и резервная копия сохранены"
    );
    let previous = stage.join("previous.app");
    exchange_bundles(current, &previous)?;
    fs::rename(&previous, &candidate)
        .context("Исходное приложение восстановлено; новый пакет сохранён как previous.app")?;
    Ok(())
}
fn replace_bundle(stage: &Path, current: &Path) -> Result<()> {
    let candidate = stage.join("VideoDock.app");
    let backup = stage.join("previous.app");
    ensure!(!profile_entry_exists(&backup)?, "Путь резервного пакета уже занят");
    exchange_bundles(current, &candidate)?;
    if let Err(error) = fs::rename(&candidate, &backup) {
        exchange_bundles(current, &candidate).with_context(|| format!(
            "Не удалось сохранить backup ({error}) и вернуть исходный пакет; новый пакет находится по штатному пути, исходный сохранён в {}",
            candidate.display()
        ))?;
        return Err(error).context("Не удалось сохранить backup; исходное приложение возвращено");
    }
    Ok(())
}
fn apply(stage: &Path, handoff: &Handoff) -> Result<()> {
    ensure!(
        handoff.parent > 1 && handoff.parent <= i32::MAX as u32,
        "Некорректный родительский процесс"
    );
    println!("Waiting for the previous application to exit");
    let deadline = Instant::now() + Duration::from_secs(120);
    while alive(handoff.parent) {
        ensure!(
            Instant::now() < deadline,
            "Приложение не завершилось вовремя"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    let current = &handoff.current;
    ensure!(
        stage.parent() == current.parent() && !handoff.profile.starts_with(current),
        "Папки установки изменились"
    );
    let parent = fs::File::open(current.parent().context("Нет каталога приложения")?)?;
    parent.try_lock().context("Установка занята другим процессом")?;
    let transaction = fs::File::open(stage)?;
    transaction.try_lock().context("Обновление ещё выполняется")?;
    ensure!(recovery::pending(current)?.is_none(), "Сначала необходимо завершить предыдущее обновление");
    // Reauthenticate both bundles after the old process exits and before any rename.
    verify_bundle(current, &plist(current, "CFBundleShortVersionString")?)?;
    let candidate = stage.join("VideoDock.app");
    validate_tree(&candidate, &candidate, &mut 0, &mut 0)?;
    verify_bundle(&candidate, &handoff.update.version)?;
    let profile_lease = crate::engine::lock_profile(&handoff.profile)?;
    snapshot_profile(stage, &handoff.profile)?;
    sync_snapshot(&stage.join("profile"))?;
    fs::File::open(stage.join("profile-manifest.json"))?.sync_all()?;
    recovery::arm(stage, handoff)?;
    println!("Verified staged bundle; replacing application");
    replace_bundle(stage, current)?;
    fs::File::open(stage)?.sync_all()?;
    parent.sync_all()?;
    drop(profile_lease);
    let mut child = None;
    let startup = (|| -> Result<()> {
        child = Some(
            Command::new(current.join("Contents/MacOS/VideoDock"))
                .env("VIDEODOCK_DATA_DIR", &handoff.profile)
                .env(ACK_ENV, stage)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?,
        );
        let child = child.as_mut().unwrap();
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            ensure!(
                child.try_wait()?.is_none(),
                "Обновлённое приложение завершилось при запуске"
            );
            if stage.join("ready").try_exists()? {
                let info = fs::symlink_metadata(stage.join("ready"))?;
                ensure!(
                    info.is_file()
                        && !info.file_type().is_symlink()
                        && fs::read_to_string(stage.join("ready"))? == child.id().to_string(),
                    "Неверное подтверждение запуска"
                );
                std::thread::sleep(Duration::from_secs(2));
                ensure!(
                    child.try_wait()?.is_none(),
                    "Приложение завершилось после загрузки интерфейса"
                );
                return Ok(());
            }
            ensure!(
                Instant::now() < deadline,
                "Нет подтверждения запуска интерфейса"
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    })();
    if let Err(error) = startup {
        if let Some(child) = child.as_mut() {
            let _ = child.kill();
            child
                .wait()
                .context("Не удалось остановить обновлённый процесс")?;
        }
        let rejected = super::quarantine_archive(&handoff.profile, &handoff.update.sha256);
        rollback(stage, current, &handoff.profile)?;
        fs::File::open(stage)?.sync_all()?;
        parent.sync_all()?;
        recovery::finish(stage, "restored")?;
        rejected.context("Не удалось исключить повторную установку пакета")?;
        return Err(error.context("Обновление отменено; исходный пакет и профиль восстановлены"));
    }
    println!("Updated GUI acknowledged startup");
    recovery::finish(stage, "updated")?;
    fs::remove_dir_all(stage).context("Обновление установлено; папка восстановления оставлена")?;
    Ok(())
}
pub fn apply_update_helper(args: &[OsString]) -> Result<()> {
    ensure!(args.len() == 1, "Некорректный вызов установщика");
    let stage = PathBuf::from(&args[0]);
    let handoff = read_handoff(&stage)?;
    ensure!(
        bundle()? == handoff.current,
        "Установщик вызван из другого приложения"
    );
    apply(&stage, &handoff)
}
pub fn recover_on_start(requested: Option<&Path>) -> Result<bool> {
    if let Some(stage) = requested {
        recovery::recover(stage)?;
        return Ok(true);
    }
    if std::env::var_os(ACK_ENV).is_some() || std::env::args_os().len() != 1 { return Ok(false); }
    let Ok(current) = bundle() else { return Ok(false) };
    if current.file_name().is_some_and(|name| name == "Recovery.app")
        && current.parent().is_some_and(|p| private_stage(p).is_ok()) {
        recovery::recover(current.parent().unwrap())?;
        return Ok(true);
    }
    if let Some(stage) = recovery::pending(&current)? {
        let helper = stage.join("Recovery.app");
        verify_bundle(&helper, &plist(&helper, "CFBundleShortVersionString")?)?;
        ensure!(Command::new(helper.join("Contents/MacOS/VideoDock"))
            .arg("--recover-macos-update").arg(stage).status()?.success(), "Восстановление отложено");
        return Err(Command::new(current.join("Contents/MacOS/VideoDock")).exec().into());
    }
    Ok(false)
}
pub fn acknowledge_launch() -> Result<()> {
    let Some(stage) = std::env::var_os(ACK_ENV) else {
        return Ok(());
    };
    let stage = PathBuf::from(stage);
    let handoff = read_handoff(&stage)?;
    ensure!(
        bundle()? == handoff.current && stage.parent() == handoff.current.parent(),
        "Подтверждение относится к другому приложению"
    );
    let mut marker = tempfile::NamedTempFile::new_in(&stage)?;
    marker.write_all(std::process::id().to_string().as_bytes())?;
    marker.as_file().sync_all()?;
    marker.persist_noclobber(stage.join("ready"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snapshot_refuses_destination_inside_source_profile() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        fs::create_dir(&stage).unwrap();
        fs::write(root.path().join("state.sqlite"), b"history").unwrap();
        assert!(snapshot_profile(&stage, root.path()).is_err());
        assert!(!stage.join("profile").exists());
        assert_eq!(fs::read(root.path().join("state.sqlite")).unwrap(), b"history");
    }
    #[test]
    fn legacy_snapshot_without_complete_profile_marker_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let profile = root.path().join("profile");
        fs::create_dir(&stage).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::write(profile.join("state.sqlite"), b"history").unwrap();
        snapshot_profile(&stage, &profile).unwrap();
        let path = stage.join("profile-manifest.json");
        let mut manifest: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        manifest.as_object_mut().unwrap().remove("profile_complete");
        fs::write(path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert!(profile_matches_snapshot(&stage, &profile).is_err());
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    }
    #[test]
    fn snapshot_tracks_and_exports_additional_profile_files() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let profile = root.path().join("profile");
        fs::create_dir(&stage).unwrap();
        fs::create_dir_all(profile.join("extra/nested")).unwrap();
        fs::create_dir(profile.join("updates")).unwrap();
        fs::write(profile.join("extra/nested/user.dat"), b"original").unwrap();
        fs::write(profile.join("state.lock"), b"lock").unwrap();
        fs::write(profile.join("updates/cache"), b"cache").unwrap();
        snapshot_profile(&stage, &profile).unwrap();
        assert_eq!(fs::read(stage.join("profile/extra/nested/user.dat")).unwrap(), b"original");
        assert!(!stage.join("profile/state.lock").exists());
        assert!(!stage.join("profile/updates").exists());
        assert!(profile_matches_snapshot(&stage, &profile).unwrap());
        #[cfg(target_os = "linux")]
        {
            let export = root.path().join("export");
            export_profile_snapshot(&stage, &export).unwrap();
            assert_eq!(fs::read(export.join("extra/nested/user.dat")).unwrap(), b"original");
        }
        fs::write(profile.join("extra/nested/user.dat"), b"changed").unwrap();
        assert!(!profile_matches_snapshot(&stage, &profile).unwrap());
    }
    #[test]
    fn macos_automatic_installation_refuses_before_filesystem_operations() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("missing");
        let update = Update {
            version: "999.0.0".into(),
            url: "https://example.invalid/update".into(),
            sha256: "0".repeat(64),
            bytes: 1,
        };
        let install = install_on_exit(&missing, &update, &missing).unwrap_err().to_string();
        let helper = apply_update_helper(&[]).unwrap_err().to_string();
        assert!(install.contains("установленное приложение"), "{install}");
        assert!(helper.contains("Некорректный вызов"), "{helper}");
        assert!(!missing.exists());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }
    #[test]
    fn staging_files_named_like_browser_locks_are_preserved_and_compared() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let profile = root.path().join("profile");
        fs::create_dir(&stage).unwrap();
        fs::create_dir_all(profile.join("staging/job")).unwrap();
        fs::create_dir(profile.join("browser")).unwrap();
        fs::write(profile.join("staging/job/LOCK"), b"partial data").unwrap();
        fs::write(profile.join("staging/job/SingletonSocket"), b"other data").unwrap();
        fs::write(profile.join("browser/LOCK"), b"browser lock").unwrap();
        snapshot_profile(&stage, &profile).unwrap();
        assert_eq!(fs::read(stage.join("profile/staging/job/LOCK")).unwrap(), b"partial data");
        assert_eq!(fs::read(stage.join("profile/staging/job/SingletonSocket")).unwrap(), b"other data");
        assert!(!stage.join("profile/browser/LOCK").exists());
        assert!(profile_matches_snapshot(&stage, &profile).unwrap());
        fs::write(profile.join("staging/job/LOCK"), b"changed").unwrap();
        assert!(!profile_matches_snapshot(&stage, &profile).unwrap());
        #[cfg(target_os = "linux")]
        {
            let export = root.path().join("export");
            export_profile_snapshot(&stage, &export).unwrap();
            assert_eq!(fs::read(export.join("staging/job/LOCK")).unwrap(), b"partial data");
        }
    }

    #[test]
    fn rollback_keeps_unchanged_profile_files_in_place() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let current = root.path().join("VideoDock.app");
        let profile = root.path().join("profile");
        fs::create_dir_all(stage.join("previous.app")).unwrap();
        fs::create_dir(&current).unwrap();
        fs::create_dir_all(profile.join("browser")).unwrap();
        fs::create_dir_all(profile.join("staging/job")).unwrap();
        fs::write(stage.join("previous.app/version"), b"old").unwrap();
        fs::write(current.join("version"), b"new").unwrap();
        fs::write(profile.join("state.sqlite"), b"history").unwrap();
        fs::write(profile.join("browser/cookies"), b"cookies").unwrap();
        fs::write(profile.join("staging/job/partial"), b"partial").unwrap();
        snapshot_profile(&stage, &profile).unwrap();
        let paths = [
            profile.join("state.sqlite"),
            profile.join("browser"),
            profile.join("browser/cookies"),
            profile.join("staging/job/partial"),
        ];
        let inodes: Vec<_> = paths.iter().map(|path| fs::metadata(path).unwrap().ino()).collect();

        rollback(&stage, &current, &profile).unwrap();
        assert_eq!(fs::read(current.join("version")).unwrap(), b"old");
        assert_eq!(fs::read(stage.join("VideoDock.app/version")).unwrap(), b"new");
        assert_eq!(
            paths.iter().map(|path| fs::metadata(path).unwrap().ino()).collect::<Vec<_>>(),
            inodes
        );
    }

    #[test]
    fn rollback_refuses_changed_partial_download() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let current = root.path().join("VideoDock.app");
        let profile = root.path().join("profile");
        fs::create_dir_all(stage.join("previous.app")).unwrap();
        fs::create_dir(&current).unwrap();
        fs::create_dir_all(profile.join("staging/job")).unwrap();
        fs::write(stage.join("previous.app/version"), b"old").unwrap();
        fs::write(current.join("version"), b"new").unwrap();
        fs::write(profile.join("staging/job/partial"), b"old partial").unwrap();
        snapshot_profile(&stage, &profile).unwrap();
        assert!(profile_matches_snapshot(&stage, &profile).unwrap());
        #[cfg(target_os = "linux")]
        {
            let export = root.path().join("export");
            export_profile_snapshot(&stage, &export).unwrap();
            assert_eq!(fs::read(export.join("staging/job/partial")).unwrap(), b"old partial");
        }
        fs::write(profile.join("staging/job/partial"), b"new partial").unwrap();

        assert!(rollback(&stage, &current, &profile).is_err());
        assert_eq!(fs::read(current.join("version")).unwrap(), b"new");
        assert_eq!(fs::read(stage.join("previous.app/version")).unwrap(), b"old");
        assert_eq!(fs::read(profile.join("staging/job/partial")).unwrap(), b"new partial");
        assert_eq!(fs::read(stage.join("profile/staging/job/partial")).unwrap(), b"old partial");
    }

    #[test]
    fn legacy_snapshot_without_staging_manifest_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let profile = root.path().join("profile");
        fs::create_dir(&stage).unwrap();
        fs::create_dir(&profile).unwrap();
        snapshot_profile(&stage, &profile).unwrap();
        let manifest = stage.join("profile-manifest.json");
        let mut data: serde_json::Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        data.as_object_mut().unwrap().remove("staging");
        fs::write(manifest, serde_json::to_vec(&data).unwrap()).unwrap();
        assert!(profile_matches_snapshot(&stage, &profile).is_err());
    }

    #[test]
    fn snapshot_without_complete_staging_marker_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let profile = root.path().join("profile");
        fs::create_dir(&stage).unwrap();
        fs::create_dir_all(profile.join("staging")).unwrap();
        snapshot_profile(&stage, &profile).unwrap();
        let manifest = stage.join("profile-manifest.json");
        let mut data: serde_json::Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        data.as_object_mut().unwrap().remove("staging_complete");
        fs::write(manifest, serde_json::to_vec(&data).unwrap()).unwrap();
        assert!(profile_matches_snapshot(&stage, &profile).is_err());
    }
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires strace and permission to trace a child process"]
    fn snapshot_syncs_files_and_directories_before_returning() {
        if let Some(root) = std::env::var_os("VIDEODOCK_SNAPSHOT_SYNC_TEST") {
            let root = PathBuf::from(root);
            snapshot_profile(&root.join("stage"), &root.join("profile")).unwrap();
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let profile = root.path().join("profile");
        fs::create_dir(&stage).unwrap();
        fs::create_dir_all(profile.join("browser/Default")).unwrap();
        fs::write(profile.join("state.sqlite"), b"history").unwrap();
        fs::write(profile.join("browser/Default/Cookies"), b"cookies").unwrap();
        let trace = root.path().join("trace");
        let status = Command::new("strace")
            .args(["-f", "-e", "trace=fsync", "-yy", "-o"])
            .arg(&trace)
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "updater::macos::tests::snapshot_syncs_files_and_directories_before_returning",
                "--ignored",
            ])
            .env("VIDEODOCK_SNAPSHOT_SYNC_TEST", root.path())
            .status()
            .unwrap();
        assert!(status.success());
        let trace = fs::read_to_string(trace).unwrap();
        for path in [
            "stage/profile-manifest.json",
            "stage/profile/state.sqlite",
            "stage/profile/browser/Default/Cookies",
            "stage/profile/browser/Default",
            "stage/profile/browser",
            "stage/profile",
            "stage",
        ] {
            let path = root.path().join(path);
            assert!(
                trace.lines().any(|line| {
                    line.split_once(">)").is_some_and(|(call, result)| {
                        call.ends_with(&format!("<{}", path.display())) && result.trim() == "= 0"
                    })
                }),
                "missing successful fsync for {}\n{}",
                path.display(), trace
            );
        }
    }

    #[test]
    fn native_executable_matches_package_architecture() {
        let file = tempfile::NamedTempFile::new().unwrap();
        for cpu_type in [0x0100_0007u32, 0x0100_000c] {
            let mut header = [0; 32];
            header[..4].copy_from_slice(&0xfeed_facfu32.to_le_bytes());
            header[4..8].copy_from_slice(&cpu_type.to_le_bytes());
            header[12..16].copy_from_slice(&2u32.to_le_bytes());
            fs::write(file.path(), header).unwrap();
            assert!(verify_executable_architecture(file.path(), cpu_type).is_ok());
            assert!(verify_executable_architecture(file.path(), cpu_type ^ 1).is_err());
            fs::write(file.path(), &header[..8]).unwrap();
            assert!(verify_executable_architecture(file.path(), cpu_type).is_err());
        }
    }
    #[test]
    fn archive_paths_are_confined() {
        for good in [
            "VideoDock.app/Contents/Info.plist",
            "__MACOSX/._VideoDock.app",
            "VideoDock.app/",
        ] {
            assert!(valid_member(good));
        }
        for bad in [
            "/VideoDock.app/x",
            "VideoDock.app/../outside",
            "VideoDock.app/./x",
            "other.app/x",
            "VideoDock.app/a\nb",
            "VideoDock.app/a\\b",
        ] {
            assert!(!valid_member(bad));
        }
    }
    #[test]
    fn links_cannot_escape_bundle() {
        let directory = tempfile::tempdir().unwrap();
        let app = directory
            .path()
            .canonicalize()
            .unwrap()
            .join("VideoDock.app");
        fs::create_dir(&app).unwrap();
        fs::write(app.join("real"), "data").unwrap();
        std::os::unix::fs::symlink("real", app.join("link")).unwrap();
        assert!(validate_tree(&app, &app, &mut 0, &mut 0).is_ok());
        fs::remove_file(app.join("link")).unwrap();
        std::os::unix::fs::symlink("../", app.join("link")).unwrap();
        assert!(validate_tree(&app, &app, &mut 0, &mut 0).is_err());
    }
    #[test]
    fn rollback_restores_database_browser_and_secrets_without_touching_downloads() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let stage = root.join("stage");
        let profile = root.join("profile");
        fs::create_dir(&stage).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::write(profile.join("state.sqlite"), "old history").unwrap();
        fs::write(profile.join("download.mp4"), "keep download").unwrap();
        let browser = profile.join("browser");
        fs::create_dir_all(browser.join("Default/Local Storage/leveldb")).unwrap();
        fs::write(browser.join("Default/Cookies"), "old cookies").unwrap();
        fs::write(
            browser.join("Default/Local Storage/leveldb/site.ldb"),
            "old site data",
        )
        .unwrap();
        fs::write(profile.join("secrets.json"), "old secrets").unwrap();
        fs::set_permissions(
            profile.join("secrets.json"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        fs::set_permissions(&browser, fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(
            "/unavailable/session/socket",
            browser.join("SingletonSocket"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            browser.join("Default/Cookies"),
            browser.join("cookie-alias"),
        )
        .unwrap();
        snapshot_profile(&stage, &profile).unwrap();
        fs::write(profile.join("state.sqlite"), "incompatible migration").unwrap();
        fs::write(profile.join("state.sqlite-wal"), "new WAL").unwrap();
        fs::write(
            browser.join("Default/Cookies"),
            "incompatible cookie migration",
        )
        .unwrap();
        fs::write(
            browser.join("Default/Local Storage/leveldb/site.ldb"),
            "migrated site data",
        )
        .unwrap();
        fs::write(profile.join("secrets.json"), "migrated secrets").unwrap();
        restore_profile(&stage, &profile).unwrap();
        assert_eq!(
            fs::read(profile.join("state.sqlite")).unwrap(),
            b"old history"
        );
        assert!(!profile.join("state.sqlite-wal").exists());
        assert_eq!(
            fs::read(browser.join("Default/Cookies")).unwrap(),
            b"old cookies"
        );
        assert_eq!(
            fs::read(browser.join("cookie-alias")).unwrap(),
            b"old cookies"
        );
        assert_eq!(
            fs::read(browser.join("Default/Local Storage/leveldb/site.ldb")).unwrap(),
            b"old site data"
        );
        assert_eq!(
            fs::read(profile.join("secrets.json")).unwrap(),
            b"old secrets"
        );
        assert_eq!(
            fs::metadata(profile.join("secrets.json")).unwrap().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::metadata(&browser).unwrap().mode() & 0o777, 0o700);
        assert!(fs::symlink_metadata(browser.join("SingletonSocket")).is_err());
        assert_eq!(
            fs::read(profile.join("download.mp4")).unwrap(),
            b"keep download"
        );
        let recovery = fs::read_dir(&profile)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .as_encoded_bytes()
                    .starts_with(b".videodock-profile-recovery-")
            })
            .unwrap();
        assert_eq!(
            fs::read(recovery.join("migrated-state.sqlite")).unwrap(),
            b"incompatible migration"
        );
        assert_eq!(
            fs::read(recovery.join("migrated-state.sqlite-wal")).unwrap(),
            b"new WAL"
        );
        assert_eq!(
            fs::read(recovery.join("migrated-secrets.json")).unwrap(),
            b"migrated secrets"
        );
        assert_eq!(
            fs::read(recovery.join("migrated-browser/Default/Cookies")).unwrap(),
            b"incompatible cookie migration"
        );
        assert_eq!(fs::metadata(&recovery).unwrap().mode() & 0o777, 0o700);
    }
    #[test]
    fn rollback_preparation_failure_leaves_live_profile_untouched() {
        let directory = tempfile::tempdir().unwrap();
        let stage = directory.path().join("stage");
        let profile = directory.path().join("profile");
        fs::create_dir(&stage).unwrap();
        fs::create_dir_all(profile.join("browser")).unwrap();
        fs::write(profile.join("state.sqlite"), b"original").unwrap();
        fs::write(profile.join("secrets.json"), b"original secrets").unwrap();
        fs::write(profile.join("browser/cookies"), b"original cookies").unwrap();
        snapshot_profile(&stage, &profile).unwrap();
        fs::write(profile.join("state.sqlite"), b"new history").unwrap();
        fs::write(profile.join("browser/cookies"), b"new cookies").unwrap();
        fs::remove_file(profile.join("secrets.json")).unwrap();
        std::os::unix::fs::symlink("state.sqlite", profile.join("secrets.json")).unwrap();
        assert!(restore_profile(&stage, &profile).is_err());
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
        assert_eq!(fs::read(profile.join("browser/cookies")).unwrap(), b"new cookies");
        assert!(fs::symlink_metadata(profile.join("secrets.json")).unwrap().file_type().is_symlink());
    }

    #[test]
    fn rollback_preparation_failure_keeps_new_bundle_and_old_backup() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let current = root.path().join("VideoDock.app");
        let profile = root.path().join("profile");
        fs::create_dir_all(stage.join("previous.app")).unwrap();
        fs::create_dir(&current).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::write(stage.join("previous.app/version"), b"old").unwrap();
        fs::write(current.join("version"), b"new").unwrap();
        fs::write(profile.join("state.sqlite"), b"old history").unwrap();
        fs::write(profile.join("secrets.json"), b"old secrets").unwrap();
        snapshot_profile(&stage, &profile).unwrap();
        fs::write(profile.join("state.sqlite"), b"new history").unwrap();
        fs::remove_file(profile.join("secrets.json")).unwrap();
        std::os::unix::fs::symlink("state.sqlite", profile.join("secrets.json")).unwrap();

        assert!(rollback(&stage, &current, &profile).is_err());
        assert_eq!(fs::read(current.join("version")).unwrap(), b"new");
        assert_eq!(fs::read(stage.join("previous.app/version")).unwrap(), b"old");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
    }

    #[test]
    fn rollback_rejects_incomplete_profile_snapshot_without_replacing_bundle() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let current = root.path().join("VideoDock.app");
        let profile = root.path().join("profile");
        fs::create_dir_all(stage.join("previous.app")).unwrap();
        fs::create_dir(&current).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::write(stage.join("previous.app/version"), b"old").unwrap();
        fs::write(current.join("version"), b"new").unwrap();
        fs::write(profile.join("state.sqlite"), b"old history").unwrap();
        snapshot_profile(&stage, &profile).unwrap();
        fs::write(profile.join("state.sqlite"), b"new history").unwrap();
        fs::remove_file(stage.join("profile/state.sqlite")).unwrap();

        assert!(rollback(&stage, &current, &profile).is_err());
        assert_eq!(fs::read(current.join("version")).unwrap(), b"new");
        assert_eq!(fs::read(stage.join("previous.app/version")).unwrap(), b"old");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
        fs::write(stage.join("profile/state.sqlite"), b"old history").unwrap();
        fs::remove_file(stage.join("profile-manifest.json")).unwrap();
        assert!(rollback(&stage, &current, &profile).is_err());
        assert_eq!(fs::read(current.join("version")).unwrap(), b"new");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
    }

    #[test]
    fn rollback_rejects_corrupt_database_and_missing_nested_browser_file() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let current = root.path().join("VideoDock.app");
        let profile = root.path().join("profile");
        fs::create_dir_all(stage.join("previous.app")).unwrap();
        fs::create_dir(&current).unwrap();
        fs::create_dir_all(profile.join("browser/Default")).unwrap();
        fs::write(stage.join("previous.app/version"), b"old").unwrap();
        fs::write(current.join("version"), b"new").unwrap();
        fs::write(profile.join("state.sqlite"), b"old history").unwrap();
        fs::write(profile.join("browser/Default/Cookies"), b"old cookies").unwrap();
        snapshot_profile(&stage, &profile).unwrap();
        fs::write(profile.join("state.sqlite"), b"new history").unwrap();
        fs::write(stage.join("profile/state.sqlite"), b"bad history").unwrap();
        assert!(rollback(&stage, &current, &profile).is_err());
        assert_eq!(fs::read(current.join("version")).unwrap(), b"new");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
        fs::write(stage.join("profile/state.sqlite"), b"old history").unwrap();
        fs::remove_file(stage.join("profile/browser/Default/Cookies")).unwrap();
        assert!(rollback(&stage, &current, &profile).is_err());
        assert_eq!(fs::read(current.join("version")).unwrap(), b"new");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
    }

    #[test]
    fn bundle_replacement_preserves_old_bundle_and_refuses_occupied_backup() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let current = root.path().join("VideoDock.app");
        fs::create_dir_all(stage.join("VideoDock.app")).unwrap();
        fs::create_dir(&current).unwrap();
        fs::write(current.join("version"), b"old").unwrap();
        fs::write(stage.join("VideoDock.app/version"), b"new").unwrap();
        replace_bundle(&stage, &current).unwrap();
        assert_eq!(fs::read(current.join("version")).unwrap(), b"new");
        assert_eq!(fs::read(stage.join("previous.app/version")).unwrap(), b"old");
        fs::create_dir(stage.join("VideoDock.app")).unwrap();
        fs::write(stage.join("VideoDock.app/version"), b"later").unwrap();
        assert!(replace_bundle(&stage, &current).is_err());
        assert_eq!(fs::read(current.join("version")).unwrap(), b"new");
        assert_eq!(fs::read(stage.join("previous.app/version")).unwrap(), b"old");
        assert_eq!(fs::read(stage.join("VideoDock.app/version")).unwrap(), b"later");
    }

    #[test]
    #[cfg(target_os = "linux")]
    #[ignore = "requires strace and ptrace"]
    fn failed_bundle_backup_preserves_both_versions() {
        if let Some(root) = std::env::var_os("VIDEODOCK_TEST_BACKUP_FAILURE_ROOT") {
            let root = PathBuf::from(root);
            let error = replace_bundle(&root.join("stage"), &root.join("VideoDock.app")).unwrap_err();
            println!("{error:#}");
            return;
        }
        for double_failure in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let stage = root.path().join("stage");
            let current = root.path().join("VideoDock.app");
            fs::create_dir_all(stage.join("VideoDock.app")).unwrap();
            fs::create_dir(&current).unwrap();
            fs::create_dir(root.path().join("profile")).unwrap();
            fs::write(root.path().join("profile/state.sqlite"), b"history").unwrap();
            fs::write(current.join("version"), b"old").unwrap();
            fs::write(stage.join("VideoDock.app/version"), b"new").unwrap();
            let mut command = Command::new("strace");
            command.args(["-f", "-e", "trace=rename,renameat2", "-e", "inject=rename:error=ENOSPC:when=1"]);
            if double_failure {
                command.args(["-e", "inject=renameat2:error=EIO:when=2"]);
            }
            let result = command.arg(std::env::current_exe().unwrap())
                .args(["--exact", "updater::macos::tests::failed_bundle_backup_preserves_both_versions", "--ignored", "--nocapture"])
                .env("VIDEODOCK_TEST_BACKUP_FAILURE_ROOT", root.path())
                .output().unwrap();
            let trace = String::from_utf8_lossy(&result.stderr);
            assert!(result.status.success(), "{trace}");
            assert!(trace.contains("ENOSPC"), "{trace}");
            if double_failure {
                assert!(trace.contains("EIO"), "{trace}");
            }
            let (installed, staged): (&[u8], &[u8]) = if double_failure {
                (b"new", b"old")
            } else {
                (b"old", b"new")
            };
            assert_eq!(fs::read(current.join("version")).unwrap(), installed);
            assert_eq!(fs::read(stage.join("VideoDock.app/version")).unwrap(), staged);
            assert_eq!(fs::read(root.path().join("profile/state.sqlite")).unwrap(), b"history");
            assert!(!stage.join("previous.app").exists());
            if !double_failure {
                replace_bundle(&stage, &current).unwrap();
                assert_eq!(fs::read(current.join("version")).unwrap(), b"new");
                assert_eq!(fs::read(stage.join("previous.app/version")).unwrap(), b"old");
            }
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    #[ignore = "requires strace and ptrace"]
    fn interrupted_bundle_replacement_keeps_application_available() {
        use std::os::unix::process::ExitStatusExt;
        if let Some(root) = std::env::var_os("VIDEODOCK_TEST_REPLACE_ROOT") {
            let root = PathBuf::from(root);
            replace_bundle(&root.join("stage"), &root.join("VideoDock.app")).unwrap();
            panic!("replacement was not interrupted");
        }
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let current = root.path().join("VideoDock.app");
        fs::create_dir_all(stage.join("VideoDock.app")).unwrap();
        fs::create_dir(&current).unwrap();
        fs::write(current.join("version"), b"old").unwrap();
        fs::write(stage.join("VideoDock.app/version"), b"new").unwrap();
        let result = Command::new("strace")
            .args(["-f", "-e", "trace=rename,renameat2", "-e", "inject=rename:signal=SIGKILL:when=1"])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", "updater::macos::tests::interrupted_bundle_replacement_keeps_application_available", "--ignored"])
            .env("VIDEODOCK_TEST_REPLACE_ROOT", root.path())
            .output().unwrap();
        let trace = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.signal() == Some(libc::SIGKILL) || result.status.code() == Some(137), "{trace}");
        assert_eq!(fs::read(current.join("version")).unwrap(), b"new");
        assert_eq!(fs::read(stage.join("VideoDock.app/version")).unwrap(), b"old");
    }

    #[test]
    #[cfg(target_os = "linux")]
    #[ignore = "requires strace and ptrace"]
    fn interrupted_rollback_keeps_application_available() {
        use std::os::unix::process::ExitStatusExt;
        if let Some(root) = std::env::var_os("VIDEODOCK_TEST_ROLLBACK_ROOT") {
            let root = PathBuf::from(root);
            rollback(&root.join("stage"), &root.join("VideoDock.app"), &root.join("profile")).unwrap();
            panic!("rollback was not interrupted");
        }
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let current = root.path().join("VideoDock.app");
        let profile = root.path().join("profile");
        fs::create_dir_all(stage.join("previous.app")).unwrap();
        fs::create_dir(&current).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::write(stage.join("previous.app/version"), b"old").unwrap();
        fs::write(current.join("version"), b"new").unwrap();
        fs::write(profile.join("state.sqlite"), b"history").unwrap();
        snapshot_profile(&stage, &profile).unwrap();

        let result = Command::new("strace")
            .args(["-f", "-e", "trace=rename,renameat2", "-e", "inject=rename:signal=SIGKILL:when=1"])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", "updater::macos::tests::interrupted_rollback_keeps_application_available", "--ignored"])
            .env("VIDEODOCK_TEST_ROLLBACK_ROOT", root.path())
            .output().unwrap();
        let trace = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.signal() == Some(libc::SIGKILL) || result.status.code() == Some(137), "{trace}");
        assert_eq!(fs::read(current.join("version")).unwrap(), b"old");
        assert_eq!(fs::read(stage.join("previous.app/version")).unwrap(), b"new");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    }

    #[test]
    fn rollback_does_not_replace_bundle_while_profile_is_in_use() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let current = root.path().join("VideoDock.app");
        let previous = stage.join("previous.app");
        let profile = root.path().join("profile");
        fs::create_dir_all(&previous).unwrap();
        fs::create_dir(&current).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::write(previous.join("version"), b"old").unwrap();
        fs::write(current.join("version"), b"new").unwrap();
        fs::write(profile.join("state.sqlite"), b"old history").unwrap();
        snapshot_profile(&stage, &profile).unwrap();
        fs::write(profile.join("state.sqlite"), b"new history").unwrap();

        let lease = crate::engine::lock_profile(&profile).unwrap();
        assert!(rollback(&stage, &current, &profile).is_err());
        assert_eq!(fs::read(current.join("version")).unwrap(), b"new");
        assert_eq!(fs::read(previous.join("version")).unwrap(), b"old");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
        drop(lease);

        assert!(rollback(&stage, &current, &profile).is_err());
        assert_eq!(fs::read(current.join("version")).unwrap(), b"new");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
        fs::write(profile.join("state.sqlite"), b"old history").unwrap();
        rollback(&stage, &current, &profile).unwrap();
        assert_eq!(fs::read(current.join("version")).unwrap(), b"old");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"old history");
        assert_eq!(fs::read(stage.join("VideoDock.app/version")).unwrap(), b"new");
    }

    #[test]
    fn rollback_preserves_changed_profile_and_both_bundles() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let current = root.path().join("VideoDock.app");
        let profile = root.path().join("profile");
        fs::create_dir_all(stage.join("previous.app")).unwrap();
        fs::create_dir(&current).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::write(stage.join("previous.app/version"), b"old").unwrap();
        fs::write(current.join("version"), b"new").unwrap();
        fs::write(profile.join("state.sqlite"), b"old history").unwrap();
        fs::write(profile.join("secrets.json"), b"old secrets").unwrap();
        fs::create_dir(profile.join("browser")).unwrap();
        fs::write(profile.join("browser/cookies"), b"old cookies").unwrap();
        snapshot_profile(&stage, &profile).unwrap();
        fs::write(profile.join("state.sqlite"), b"new history").unwrap();

        assert!(rollback(&stage, &current, &profile).is_err());
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
        fs::write(profile.join("state.sqlite"), b"old history").unwrap();
        fs::write(profile.join("secrets.json"), b"new secrets").unwrap();
        assert!(rollback(&stage, &current, &profile).is_err());
        assert_eq!(fs::read(profile.join("secrets.json")).unwrap(), b"new secrets");
        fs::write(profile.join("secrets.json"), b"old secrets").unwrap();
        fs::write(profile.join("browser/cookies"), b"new cookies").unwrap();
        assert!(rollback(&stage, &current, &profile).is_err());
        assert_eq!(fs::read(profile.join("browser/cookies")).unwrap(), b"new cookies");
        assert_eq!(fs::read(current.join("version")).unwrap(), b"new");
        assert_eq!(fs::read(stage.join("previous.app/version")).unwrap(), b"old");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"old history");
        assert_eq!(fs::read(stage.join("profile/state.sqlite")).unwrap(), b"old history");
    }

    #[test]
    fn rollback_keeps_current_bundle_when_previous_bundle_cannot_be_restored() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let current = root.path().join("VideoDock.app");
        let profile = root.path().join("profile");
        fs::create_dir(&stage).unwrap();
        fs::create_dir(&current).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::write(current.join("version"), b"new").unwrap();
        fs::write(profile.join("state.sqlite"), b"new history").unwrap();
        snapshot_profile(&stage, &profile).unwrap();
        assert!(rollback(&stage, &current, &profile).is_err());
        assert_eq!(fs::read(current.join("version")).unwrap(), b"new");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
        fs::create_dir(stage.join("VideoDock.app")).unwrap();
        fs::write(stage.join("VideoDock.app/version"), b"saved").unwrap();
        assert!(rollback(&stage, &current, &profile).is_err());
        assert_eq!(fs::read(current.join("version")).unwrap(), b"new");
        assert_eq!(fs::read(stage.join("VideoDock.app/version")).unwrap(), b"saved");
    }

    #[test]
    fn browser_backup_rejects_external_links_and_is_bounded() {
        let directory = tempfile::tempdir().unwrap();
        let browser = directory.path().join("browser");
        fs::create_dir(&browser).unwrap();
        let external = directory.path().join("download.mp4");
        fs::write(&external, "do not copy").unwrap();
        std::os::unix::fs::symlink(&external, browser.join("external")).unwrap();
        assert!(
            copy_browser(
                &browser,
                &directory.path().join("snapshot"),
                &browser,
                &mut 0,
                &mut 0,
                0,
                true
            )
            .is_err()
        );
        assert_eq!(fs::read(&external).unwrap(), b"do not copy");
        fs::remove_file(browser.join("external")).unwrap();
        assert!(
            copy_browser(
                &browser,
                &directory.path().join("bounded"),
                &browser,
                &mut 100_000,
                &mut 0,
                0,
                true
            )
            .is_err()
        );
    }
    #[test]
    fn staging_must_be_private_and_not_a_symlink() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().canonicalize().unwrap();
        let stage = tempfile::Builder::new()
            .prefix(STAGE_PREFIX)
            .tempdir_in(&root)
            .unwrap();
        fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(private_stage(stage.path()).is_ok());
        fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_stage(stage.path()).is_err());
        fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let alias = root.join(".videodock-update-alias");
        std::os::unix::fs::symlink(stage.path(), &alias).unwrap();
        assert!(private_stage(&alias).is_err());
    }

    #[test]
    fn interrupted_bundle_exchange_identifies_the_original_before_and_after_backup_rename() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        let current = root.path().join("VideoDock.app");
        let candidate = stage.join("VideoDock.app");
        fs::create_dir(&current).unwrap();
        fs::create_dir_all(&candidate).unwrap();
        let pair = recovery::BundlePair::record(&current, &candidate).unwrap();
        assert_eq!(pair.original(&stage, &current).unwrap(), current);
        exchange_bundles(&current, &candidate).unwrap();
        assert_eq!(pair.original(&stage, &current).unwrap(), candidate);
        let backup = stage.join("previous.app");
        fs::rename(&candidate, &backup).unwrap();
        assert_eq!(pair.original(&stage, &current).unwrap(), backup);
        fs::rename(&current, root.path().join("retained.app")).unwrap();
        fs::create_dir(&current).unwrap();
        assert!(pair.original(&stage, &current).is_err());
        assert!(backup.is_dir());
    }
    #[test]
    #[ignore = "native signed GUI fixture; scripts/rust/check-macos-update.py"]
    fn native_handoff() {
        let current = PathBuf::from(std::env::var_os("VIDEODOCK_FIXTURE_CURRENT").unwrap());
        let archive = PathBuf::from(std::env::var_os("VIDEODOCK_FIXTURE_ARCHIVE").unwrap());
        let profile = PathBuf::from(std::env::var_os("VIDEODOCK_FIXTURE_PROFILE").unwrap());
        let update: Update =
            serde_json::from_str(&std::env::var("VIDEODOCK_FIXTURE_UPDATE").unwrap()).unwrap();
        let result = stage_and_handoff(&current, &archive, &update, &profile, std::process::id());
        if std::env::var_os("VIDEODOCK_FIXTURE_REJECT").is_some() {
            assert!(result.is_err(), "Unsafe archive was accepted");
        } else {
            result.unwrap();
        }
    }
}
