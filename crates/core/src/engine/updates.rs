use super::*;

pub(super) fn start(inner: &Arc<Inner>) -> Result<()> {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    {
        let weak = Arc::downgrade(inner);
        let cancel = inner.shutdown.clone();
        runtime()?.spawn(async move {
            let mut delay = Duration::from_secs(20);
            loop {
                tokio::select! { _ = cancel.cancelled() => break, _ = tokio::time::sleep(delay) => {} }
                let Some(inner) = weak.upgrade() else { break };
                if lock(&inner.state)["settings"]["autoUpdate"] == true { let _ = check(&inner, false); }
                delay = Duration::from_secs(30 * 60);
            }
        });
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    let _ = inner;
    Ok(())
}
pub(super) fn check(inner: &Arc<Inner>, manual: bool) -> Result<()> {
    if inner.updating.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let inner = inner.clone();
    runtime()?.spawn(async move {
        let previous = lock(&inner.state)["update"].clone();
        let result = async {
            let client = queue::catalog(&inner)?.client();
            let Some((update, notes)) = crate::updater::check_with_notes(&client).await? else { return Ok(None) };
            let mut value = serde_json::to_value(&update)?;
            if !notes.is_empty() {
                value["notes"] = json!(notes);
            } else if previous["version"] == value["version"] && previous["notes"].is_string() {
                value["notes"] = previous["notes"].clone();
            }
            if !manual && hidden(&lock(&inner.state), &value["version"], now()) {
                return Ok(None);
            }
            if crate::updater::rejected(&inner.directory, &update)? {
                value["status"] = json!("rejected");
                return Ok(Some(value));
            }
            if crate::updater::automatic_updates_supported() && lock(&inner.state)["settings"]["autoUpdate"] == true {
                if crate::updater::cached(&inner.directory, &previous).is_none_or(|cached| cached.version != update.version || cached.sha256 != update.sha256 || cached.bytes != update.bytes || cached.url != update.url) {
                    change(&inner, |state| { if previous["status"] != "ready" { state["update"] = value.clone(); state["update"]["status"] = json!("downloading"); } Ok(()) })?;
                    crate::updater::download(&client, &update, &inner.directory, &inner.shutdown).await?;
                }
                value["status"] = json!("ready");
            } else { value["status"] = json!("available"); }
            Ok::<_, anyhow::Error>(Some(value))
        };
        let result = tokio::select! { _ = inner.shutdown.cancelled() => { inner.updating.store(false, Ordering::SeqCst); return; }, result = result => result };
        inner.updating.store(false, Ordering::SeqCst);
        match result {
            Ok(Some(value)) => {
                let _ = change(&inner, |state| {
                    if value["status"] == "rejected" {
                        state["notice"] = json!("Этот пакет обновления не запустился и был отменён. VideoDock дождётся исправленного пакета.");
                    }
                    if manual && previous["version"] != value["version"] {
                        state["_update_manual"] = value["version"].clone();
                    }
                    state["update"] = value;
                    Ok(())
                });
            }
            Ok(None) if manual => notice(&inner, "Установлена актуальная версия"),
            Err(_) => { let _ = change(&inner, |state| { state["update"] = if crate::updater::cached(&inner.directory, &previous).is_some() { previous } else { Value::Null }; if manual { state["notice"] = json!("Не удалось получить обновление. Проверьте подключение и повторите проверку."); } Ok(()) }); }
            _ => {}
        }
    });
    Ok(())
}

pub(super) fn hidden(state: &Value, version: &Value, time: u64) -> bool {
    version.is_string() && state["_update_manual"] != *version
        && (state["_skip_update"] == *version
            || (state["_later_update"] == *version && state["_remind_at"].as_u64().unwrap_or(0) > time))
}

pub(super) fn decide(inner: &Inner, action: &Value) -> Result<()> {
    change(inner, |state| {
        let version = &action["version"];
        ensure!(version.is_string() && state["update"]["version"] == *version,
                "Версия обновления изменилась. Повторите проверку.");
        state["_update_manual"] = Value::Null;
        state["_install_requested"] = Value::Null;
        match action["command"].as_str() {
            Some("update_install") => {
                ensure!(state["update"]["status"] == "ready" && state["settings"]["autoUpdate"] == true
                    && state["capabilities"]["auto_update"] == true, "Обновление ещё не готово");
                state["_install_requested"] = version.clone();
            }
            Some("update_skip") => state["_skip_update"] = version.clone(),
            Some("update_later") => {
                state["_skip_update"] = Value::Null;
                state["_later_update"] = version.clone();
                state["_remind_at"] = json!(now() + 86400);
            }
            _ => anyhow::bail!("Неизвестное действие обновления"),
        }
        Ok(())
    })
}

#[test]
fn choices_match_only_the_announced_release() {
    let version = json!("1.2.3");
    let mut state = json!({"_later_update":version,"_remind_at":100});
    assert!(hidden(&state,&version,99));
    assert!(!hidden(&state,&version,100));
    state["_skip_update"] = version.clone();
    assert!(hidden(&state,&version,120));
    assert!(!hidden(&state,&json!("1.2.4"),120));
    state["_update_manual"] = version.clone();
    assert!(!hidden(&state,&version,120));
}
