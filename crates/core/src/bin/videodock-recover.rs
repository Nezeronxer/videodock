#[cfg(target_os = "linux")]
fn main() {
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    use std::path::{Path, PathBuf};
    if args.is_empty() && std::env::args_os().next().as_deref()
        .and_then(|arg| Path::new(arg).file_name()).is_some_and(|name| name == "videodock")
    {
        args.push("--launch-default".into());
    }
    use videodock_core::updater::linux::{export_install_previous, export_previous_recovery, inspect_interrupted_install, launch_with_recovery, prepare_interrupted_install, recover_discovered_transaction, recover_pending_transaction, restore_interrupted_install};
    let result = match args.as_slice() {
        [mode] if mode == "--check-launcher" => {
            println!("videodock-launcher-v1");
            Ok(())
        }
        [mode, handoff, installed] if mode == "--apply-linux-update" => {
            videodock_core::updater::linux::apply_update_helper(&[handoff.clone(), installed.clone()])
        }
        [mode, stage, installed, profile] if mode == "--prepare-install" => {
            prepare_interrupted_install(Path::new(stage), Path::new(installed), Path::new(profile))
        }
        [mode, stage, installed, profile] if mode == "--restore-install" => {
            restore_interrupted_install(Path::new(stage), Path::new(installed), Path::new(profile))
        }
        [mode, stage, installed] if mode == "--inspect-install" => {
            inspect_interrupted_install(Path::new(stage), Path::new(installed))
                .map(|phase| println!("{}", serde_json::json!({ "phase": phase })))
        }
        [mode] if mode == "--launch-default" => {
            (|| {
                let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| anyhow::anyhow!("Нет HOME"))?);
                anyhow::ensure!(home.is_absolute(), "HOME должен быть абсолютным путём");
                let profile = match std::env::var_os("VIDEODOCK_DATA_DIR") {
                    Some(path) => PathBuf::from(path),
                    None => std::env::var_os("XDG_DATA_HOME")
                        .map(PathBuf::from)
                        .filter(|path| path.is_absolute())
                        .unwrap_or_else(|| home.join(".local/share"))
                        .join("videodock"),
                };
                launch_with_recovery(&home.join(".local/lib/videodock/videodock"), &profile)
            })()
        }
        [mode, stage, installed, profile, destination] if mode == "--export-previous" || mode == "--export-current" => {
            export_previous_recovery(Path::new(stage), Path::new(installed), Path::new(profile), Path::new(destination), mode == "--export-current")
        }
        [mode, stage, installed, profile, destination] if mode == "--export-install-previous" => {
            export_install_previous(Path::new(stage), Path::new(installed), Path::new(profile), Path::new(destination))
        }
        [mode, installed, profile] if mode == "--launch" => {
            launch_with_recovery(Path::new(installed), Path::new(profile))
        }
        [installed, profile] => {
            let installed = Path::new(installed);
            let profile = Path::new(profile);
            recover_discovered_transaction(installed, profile)
        }
        [stage, installed, profile] => {
            recover_pending_transaction(Path::new(stage), Path::new(installed), Path::new(profile))
        }
        _ => Err(anyhow::anyhow!("Ожидаются пути программы и профиля, при необходимости с путём транзакции")),
    };
    if let Err(error) = result {
        eprintln!("Восстановление VideoDock: {error:#}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("Восстановление доступно только на Linux");
    std::process::exit(1);
}
