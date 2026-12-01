use super::*;

#[derive(Serialize, Deserialize)]
pub(super) struct BundlePair {
    old: (u64, u64),
    new: (u64, u64),
}

fn identity(path: &Path) -> Result<(u64, u64)> {
    let info = fs::symlink_metadata(path)?;
    ensure!(info.is_dir(), "Ожидался каталог приложения");
    Ok((info.dev(), info.ino()))
}

impl BundlePair {
    pub(super) fn record(current: &Path, candidate: &Path) -> Result<Self> {
        let old = identity(current)?;
        let new = identity(candidate)?;
        ensure!(
            old.0 == new.0 && old != new,
            "Пакеты должны быть разными каталогами на одном томе"
        );
        Ok(Self { old, new })
    }

    pub(super) fn original(&self, stage: &Path, current: &Path) -> Result<PathBuf> {
        let installed = identity(current)?;
        ensure!(
            installed == self.old || installed == self.new,
            "Установка изменилась после подготовки обновления"
        );
        let mut other = None;
        for name in ["VideoDock.app", "previous.app"] {
            let slot = stage.join(name);
            if profile_entry_exists(&slot)? {
                let expected = if installed == self.old {
                    self.new
                } else {
                    self.old
                };
                ensure!(
                    other.is_none() && identity(&slot)? == expected,
                    "Сохранённые пакеты не совпадают с журналом"
                );
                other = Some(slot);
            }
        }
        let other = other.context("Отсутствует второй пакет транзакции")?;
        Ok(if installed == self.old {
            current.to_owned()
        } else {
            other
        })
    }
}

#[derive(Serialize, Deserialize)]
struct Journal {
    pair: BundlePair,
    previous_version: String,
    handoff_sha256: String,
}

fn handoff_hash(stage: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    Ok(format!(
        "{:x}",
        Sha256::digest(fs::read(stage.join("handoff.json"))?)
    ))
}

fn durable_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("Нет каталога журнала")?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

fn launch_agent(stage: &Path) -> Result<(PathBuf, String)> {
    let home = PathBuf::from(std::env::var_os("HOME").context("Нет домашнего каталога")?)
        .canonicalize()?;
    let mut folder = home;
    for part in ["Library", "LaunchAgents"] {
        folder.push(part);
        match fs::create_dir(&folder) {
            Ok(()) => {
                fs::File::open(folder.parent().unwrap())?.sync_all()?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let info = fs::symlink_metadata(&folder)?;
        ensure!(
            info.is_dir() && info.uid() == unsafe { libc::geteuid() } && info.mode() & 0o022 == 0,
            "Небезопасный каталог восстановления при входе"
        );
    }
    let suffix = stage
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix(STAGE_PREFIX))
        .context("Неверное имя транзакции")?;
    ensure!(
        !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphanumeric()),
        "Неверное имя транзакции"
    );
    let label = format!("com.nezeronxer.videodock.recover.{suffix}");
    let stage_text = stage.to_str().context("Недопустимый путь пакета")?;
    ensure!(
        !stage_text.chars().any(char::is_control),
        "Недопустимый путь пакета"
    );
    let escaped = stage_text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>{label}</string>
<key>ProgramArguments</key><array><string>{escaped}/Recovery.app/Contents/MacOS/VideoDock</string><string>--recover-macos-update</string><string>{escaped}</string></array>
<key>RunAtLoad</key><true/>
</dict></plist>
"#
    );
    Ok((folder.join(format!("{label}.plist")), plist))
}

pub(super) fn arm(stage: &Path, handoff: &Handoff) -> Result<()> {
    let current = &handoff.current;
    let previous_version = plist(current, "CFBundleShortVersionString")?;
    let pair = BundlePair::record(current, &stage.join("VideoDock.app"))?;
    let recovery = stage.join("Recovery.app");
    ensure!(
        !profile_entry_exists(&recovery)?,
        "Путь независимого восстановления уже занят"
    );
    output(Command::new("/usr/bin/ditto").arg(current).arg(&recovery))?;
    verify_bundle(&recovery, &previous_version)?;
    sync_snapshot(&recovery)?;
    sync_snapshot(&stage.join("VideoDock.app"))?;
    fs::File::open(stage.join("handoff.json"))?.sync_all()?;
    let journal = Journal {
        pair,
        previous_version,
        handoff_sha256: handoff_hash(stage)?,
    };
    durable_file(&stage.join("recovery.json"), &serde_json::to_vec(&journal)?)?;
    fs::File::open(stage.parent().unwrap())?.sync_all()?;
    let (agent, content) = launch_agent(stage)?;
    durable_file(&agent, content.as_bytes())
}

pub(super) fn finish(stage: &Path, state: &str) -> Result<()> {
    let outcome = format!("{} {state}", handoff_hash(stage)?);
    let path = stage.join("outcome");
    if profile_entry_exists(&path)? {
        ensure!(
            fs::symlink_metadata(&path)?.is_file() && fs::read_to_string(path)? == outcome,
            "Подтверждение обновления изменилось"
        );
    } else {
        durable_file(&path, outcome.as_bytes())?;
    }
    let (agent, content) = launch_agent(stage)?;
    if profile_entry_exists(&agent)? {
        let info = fs::symlink_metadata(&agent)?;
        ensure!(
            info.is_file()
                && info.uid() == unsafe { libc::geteuid() }
                && info.nlink() == 1
                && info.len() == content.len() as u64
                && fs::read_to_string(&agent)? == content,
            "Запись восстановления при входе изменена"
        );
        fs::remove_file(&agent)?;
        fs::File::open(agent.parent().unwrap())?.sync_all()?;
    }
    Ok(())
}

pub(super) fn recover(stage: &Path) -> Result<()> {
    let handoff = read_handoff(stage)?;
    let parent = fs::File::open(stage.parent().context("Нет каталога приложения")?)?;
    parent
        .try_lock()
        .context("Установка занята другим процессом")?;
    let locked = fs::File::open(stage)?;
    locked.try_lock().context("Обновление ещё выполняется")?;
    ensure!(
        stage.parent() == handoff.current.parent()
            && handoff.current.canonicalize()? == handoff.current
            && handoff.profile.canonicalize()? == handoff.profile
            && !handoff.profile.starts_with(stage)
            && !handoff.profile.starts_with(&handoff.current),
        "Неверные пути восстановления"
    );
    let path = stage.join("recovery.json");
    let info = fs::symlink_metadata(&path)?;
    ensure!(
        info.is_file()
            && info.nlink() == 1
            && info.uid() == unsafe { libc::geteuid() }
            && info.len() < 4096,
        "Небезопасный журнал восстановления"
    );
    let journal: Journal = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(
        journal.handoff_sha256 == handoff_hash(stage)?,
        "Журнал относится к другому обновлению"
    );
    let helper = stage.join("Recovery.app");
    ensure!(
        bundle()? == helper,
        "Восстановление должно выполняться из независимой копии"
    );
    verify_bundle(&helper, &journal.previous_version)?;
    let old = journal.pair.original(stage, &handoff.current)?;
    verify_bundle(&old, &journal.previous_version)?;
    if profile_entry_exists(&stage.join("outcome"))? {
        return finish(
            stage,
            if old == handoff.current {
                "restored"
            } else {
                "updated"
            },
        );
    }
    let _lease = crate::engine::lock_profile(&handoff.profile)
        .context("Профиль занят; восстановление отложено")?;
    if old != handoff.current {
        ensure!(
            profile_matches_snapshot(stage, &handoff.profile)?,
            "Профиль изменился; текущие данные, прежний профиль и оба приложения сохранены"
        );
        exchange_bundles(&old, &handoff.current)?;
    }
    fs::File::open(stage)?.sync_all()?;
    fs::File::open(stage.parent().unwrap())?.sync_all()?;
    super::super::quarantine_archive(&handoff.profile, &handoff.update.sha256)?;
    finish(stage, "restored")
}

pub(super) fn pending(current: &Path) -> Result<Option<PathBuf>> {
    let mut pending = None;
    for entry in fs::read_dir(current.parent().context("Нет каталога приложения")?)?
    {
        let entry = entry?;
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(STAGE_PREFIX)
        {
            continue;
        }
        let stage = entry.path();
        if private_stage(&stage).is_err()
            || !profile_entry_exists(&stage.join("recovery.json"))?
            || profile_entry_exists(&stage.join("outcome"))?
        {
            continue;
        }
        if read_handoff(&stage)?.current == current {
            ensure!(
                pending.is_none(),
                "Найдено несколько незавершённых обновлений"
            );
            pending = Some(stage);
        }
    }
    Ok(pending)
}
