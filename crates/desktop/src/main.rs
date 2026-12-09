#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod bridge;

use cxx_qt_lib::{QQmlApplicationEngine, QQuickStyle, QString, QUrl};
#[cfg(target_os = "linux")]
fn ensure_installation_complete(lease: Option<&std::fs::File>) -> std::io::Result<()> {
    let executable = std::env::current_exe()?;
    let Some(installation) = executable.parent() else { return Ok(()) };
    let Some(parent) = installation.parent() else { return Ok(()) };
    if executable.file_name().is_none_or(|name| name != "videodock")
        || installation.file_name().is_none_or(|name| name != "videodock")
        || !parent.ends_with(".local/lib")
    {
        return Ok(());
    }
    for entry in std::fs::read_dir(parent)? {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b".videodock-install.") {
            if let (Some(lease), Some(stage), Some(profile)) = (
                lease,
                std::env::var_os("VIDEODOCK_UPDATE_STAGE"),
                std::env::var_os("VIDEODOCK_DATA_DIR"),
            ) {
                if entry.path() == std::path::Path::new(&stage)
                    && videodock_core::updater::linux::validate_update_installation_stage(
                        &executable, std::path::Path::new(&stage), lease, std::path::Path::new(&profile)
                    ).is_ok()
                {
                    continue;
                }
            }
            return Err(std::io::Error::other(format!(
                "Незавершённая установка: {}", entry.path().display()
            )));
        }
    }
    Ok(())
}

fn main() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--version")) {
        println!("VideoDock {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    #[cfg(target_os = "linux")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--apply-linux-update")) {
        let args: Vec<_> = std::env::args_os().skip(2).collect();
        if let Err(error) = videodock_core::updater::linux::apply_update_helper(&args) {
            eprintln!("Обновление VideoDock: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(target_os = "macos")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--apply-macos-update")) {
        let args: Vec<_> = std::env::args_os().skip(2).collect();
        if let Err(error) = videodock_core::updater::macos::apply_update_helper(&args) {
            eprintln!("Обновление VideoDock: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let restore = std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--recover-macos-update"));
        let stage = restore.then(|| std::env::args_os().nth(2)).flatten().map(std::path::PathBuf::from);
        if restore && (stage.is_none() || std::env::args_os().len() != 3) { std::process::exit(2); }
        match videodock_core::updater::macos::recover_on_start(stage.as_deref()) {
            Ok(true) => return,
            Ok(false) => {}
            Err(error) => {
                eprintln!("Восстановление VideoDock: {error:#}");
                std::process::exit(1);
            }
        }
    }
    #[cfg(target_os = "linux")]
    let _updated_installation = match videodock_core::updater::linux::prepare_update_installation_lease() {
        Ok(lease) => lease,
        Err(error) => {
            eprintln!("Не удалось подготовить блокировку VideoDock: {error:#}");
            std::process::exit(1);
        }
    };
    #[cfg(target_os = "linux")]
    if let Err(error) = ensure_installation_complete(_updated_installation.as_ref()) {
        eprintln!("Не удалось запустить VideoDock: {error}");
        if std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some() {
            bridge::show_installation_error(&error.to_string());
        }
        std::process::exit(1);
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--youtube-proof")) {
        eprintln!("YouTube confirmation requires the interactive browser.");
        std::process::exit(2);
    }
    #[cfg(target_os = "linux")]
    if _updated_installation.is_some() {
        // This runs before Qt or application threads start.
        unsafe { std::env::remove_var("VIDEODOCK_UPDATE_DIRECTORY_FD"); }
    }
    #[cfg(target_os = "linux")]
    let handoff = match videodock_core::updater::linux::prepare_launch_handoff() {
        Ok(handoff) => handoff,
        Err(error) => {
            eprintln!("Не удалось подготовить запуск VideoDock: {error:#}");
            std::process::exit(1);
        }
    };
    #[cfg(target_os = "linux")]
    if handoff.is_some() {
        // This runs before Qt or application threads start.
        unsafe {
            std::env::remove_var("VIDEODOCK_LAUNCH_LOCK_FD");
            std::env::remove_var("VIDEODOCK_LAUNCH_READY_FD");
            std::env::remove_var("VIDEODOCK_LAUNCH_DIRECTORY_FD");
        }
    }
    bridge::initialize_webengine();
    let mut application = bridge::create_application();
    if bridge::prepare_profile().is_err() {
        eprintln!("Не удалось открыть защищённые данные VideoDock");
        std::process::exit(1);
    }
    #[cfg(target_os = "linux")]
    let _installation = handoff.and_then(|handoff| handoff.profile_locked());
    QQuickStyle::set_style(&QString::from("Basic"));
    let mut engine = QQmlApplicationEngine::new();
    if let Some(mut engine) = engine.as_mut() {
        engine
            .as_mut()
            .on_object_creation_failed(|_, _| {
                std::process::exit(1);
            })
            .release();
        engine.load(&QUrl::from("qrc:/qt/qml/VideoDock/qml/Main.qml"));
        #[cfg(target_os = "macos")]
        if let Err(error) = videodock_core::updater::macos::acknowledge_launch() {
            eprintln!("Не удалось подтвердить запуск обновления: {error:#}");
            std::process::exit(1);
        }
        #[cfg(target_os = "linux")]
        if let Err(error) = videodock_core::updater::linux::acknowledge_launch() {
            eprintln!("Не удалось подтвердить запуск обновления: {error:#}");
            std::process::exit(1);
        }
    }
    if let Some(application) = application.as_mut() {
        application.exec();
        bridge::finish();
    }
}
