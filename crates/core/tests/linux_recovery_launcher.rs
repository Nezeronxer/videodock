#![cfg(target_os = "linux")]

use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::{MetadataExt, PermissionsExt}, path::Path, process::Command};

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn stage_journal_recovery(parent: &Path, recovery: &Path) {
    let root = parent.join("videodock-recovery");
    let version = root.join(sha(&fs::read(recovery).unwrap()));
    fs::create_dir_all(&version).unwrap();
    for directory in [&root, &version] {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let copy = version.join("videodock-recover");
    fs::copy(recovery, &copy).unwrap();
    fs::set_permissions(copy, fs::Permissions::from_mode(0o755)).unwrap();
}

fn fixture_tree_sha(directory: &Path) -> String {
    let mut digest = Sha256::new();
    digest.update(0u64.to_le_bytes());
    digest.update((fs::metadata(directory).unwrap().mode() & 0o7777).to_le_bytes());
    digest.update(b"D");
    for name in ["resource", "videodock"] {
        let path = directory.join(name);
        let contents = fs::read(&path).unwrap();
        digest.update((name.len() as u64).to_le_bytes());
        digest.update(name.as_bytes());
        digest.update((fs::metadata(path).unwrap().mode() & 0o7777).to_le_bytes());
        digest.update(b"F");
        digest.update((contents.len() as u64).to_le_bytes());
        digest.update(contents);
    }
    format!("{:x}", digest.finalize())
}

#[test]
fn prepared_install_journal_restores_interrupted_real_transaction() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join(".local/lib");
    let installed = parent.join("videodock");
    let stage = parent.join(".videodock-install.fixture");
    let candidate = stage.join("videodock");
    let profile = temp.path().join("profile");
    fs::create_dir_all(&installed).unwrap();
    fs::create_dir(&stage).unwrap();
    fs::set_permissions(&stage, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(&candidate).unwrap();
    fs::create_dir(&profile).unwrap();
    fs::write(profile.join("state.sqlite"), b"history").unwrap();
    fs::write(installed.join("videodock"), b"#!/bin/sh\nprintf old > \"$VIDEODOCK_DATA_DIR/started\"\n").unwrap();
    fs::write(installed.join("resource"), b"old resource").unwrap();
    fs::write(candidate.join("videodock"), b"#!/bin/sh\nprintf new > \"$VIDEODOCK_DATA_DIR/started\"\n").unwrap();
    fs::write(candidate.join("resource"), b"new resource").unwrap();
    for directory in [&installed, &candidate] {
        fs::set_permissions(directory.join("videodock"), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    let previous_recovery = std::env::var_os("VIDEODOCK_PREVIOUS_RECOVERY");
    let preparation_recovery = previous_recovery.as_deref().map(Path::new).unwrap_or(Path::new(recovery));
    let unguarded = Command::new(recovery).arg("--prepare-install")
        .args([&stage, &installed, &profile]).output().unwrap();
    assert!(!unguarded.status.success(), "preparation must require inherited locks");
    assert!(!stage.join("installation.json").exists());
    let wrong_lock = Command::new("sh").arg("-c").arg(
        "exec 9< \"$1\"; flock -n 9 || exit; exec 6<> \"$4/videodock/videodock\"; \
         \"$3\" --prepare-install \"$4\" \"$5\" \"$2\""
    ).arg("prepare").args([&parent, &profile, Path::new(recovery), &stage, &installed])
        .output().unwrap();
    assert!(!wrong_lock.status.success(), "a descriptor for another file must be refused");
    assert!(!stage.join("installation.json").exists());
    let failed_stage = parent.join(".videodock-preparing-install.missing");
    let failed_candidate = failed_stage.join("videodock");
    fs::create_dir(&failed_stage).unwrap();
    fs::set_permissions(&failed_stage, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(&failed_candidate).unwrap();
    fs::copy(candidate.join("videodock"), failed_candidate.join("videodock")).unwrap();
    fs::copy(candidate.join("resource"), failed_candidate.join("resource")).unwrap();
    let missing_copy = Command::new("sh").arg("-c").arg(
        "exec 9< \"$1\"; flock -n 9 || exit; exec 6<> \"$2/state.lock\"; flock -n 6 || exit; \
         \"$3\" --prepare-install \"$4\" \"$5\" \"$2\""
    ).arg("prepare").args([&parent, &profile, Path::new(recovery), &failed_stage, &installed])
        .output().unwrap();
    assert!(!missing_copy.status.success(), "preparation must reject a missing independent recovery");
    assert!(!failed_stage.join("installation.json").exists());
    assert_eq!(fs::read(installed.join("resource")).unwrap(), b"old resource");
    assert_eq!(fs::read(candidate.join("resource")).unwrap(), b"new resource");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    stage_journal_recovery(&parent, Path::new(recovery));
    let prepared = Command::new("sh").arg("-c").arg(
        "exec 9< \"$1\"; flock -n 9 || exit; exec 6<> \"$2/state.lock\"; flock -n 6 || exit; \
         \"$3\" --prepare-install \"$4\" \"$5\" \"$2\" || exit; \
         if flock -n \"$1\" true; then exit 31; fi; \
         if flock -n \"$2/state.lock\" true; then exit 32; fi"
    ).arg("prepare").args([&parent, &profile, preparation_recovery, &stage, &installed])
        .output().unwrap();
    assert!(prepared.status.success(), "{}", String::from_utf8_lossy(&prepared.stderr));
    let journal: serde_json::Value = serde_json::from_slice(&fs::read(stage.join("installation.json")).unwrap()).unwrap();
    if previous_recovery.is_some() {
        assert!(journal.get("format_version").is_none(), "expected a legacy journal");
        assert!(journal.get("recovery_sha256").is_none(), "expected an unbound legacy journal");
    } else {
        assert_eq!(journal["format_version"], 1);
        assert_eq!(journal["recovery_sha256"], sha(&fs::read(recovery).unwrap()));
    }
    assert_eq!(journal["profile"], profile.to_str().unwrap());
    assert_eq!(journal["previous_tree_sha256"], fixture_tree_sha(&installed));
    assert_eq!(journal["candidate_tree_sha256"], fixture_tree_sha(&candidate));
    assert_eq!(fs::read(stage.join("profile/state.sqlite")).unwrap(), b"history");
    let swap = parent.join("swap");
    fs::rename(&installed, &swap).unwrap();
    fs::rename(&candidate, &installed).unwrap();
    fs::rename(&swap, &candidate).unwrap();
    let journal_path = stage.join("installation.json");
    let mut extended = journal.clone();
    extended["future_recovery_semantics"] = serde_json::json!(true);
    fs::write(&journal_path, serde_json::to_vec(&extended).unwrap()).unwrap();
    let rejected = Command::new(recovery).arg("--launch")
        .args([&installed.join("videodock"), &profile]).output().unwrap();
    assert!(!rejected.status.success(), "unknown journal fields must prevent recovery and launch");
    assert_eq!(fs::read(installed.join("resource")).unwrap(), b"new resource");
    assert_eq!(fs::read(candidate.join("resource")).unwrap(), b"old resource");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    assert!(!profile.join("started").exists(), "unknown journal started an application");
    assert!(stage.is_dir());
    if previous_recovery.is_none() {
        fs::write(&journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();
        let other_recovery = temp.path().join("different-recovery");
        let mut bytes = fs::read(recovery).unwrap();
        bytes.push(0);
        fs::write(&other_recovery, bytes).unwrap();
        fs::set_permissions(&other_recovery, fs::Permissions::from_mode(0o700)).unwrap();
        let rejected = Command::new(&other_recovery).arg("--restore-install")
            .args([&stage, &installed, &profile]).output().unwrap();
        assert!(!rejected.status.success(), "a different recovery must not restore a bound journal");
        assert_eq!(fs::read(installed.join("resource")).unwrap(), b"new resource");
        assert_eq!(fs::read(candidate.join("resource")).unwrap(), b"old resource");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    }
    let mut invalid_binding = journal.clone();
    invalid_binding["recovery_sha256"] = serde_json::json!("not-a-sha256");
    fs::write(&journal_path, serde_json::to_vec(&invalid_binding).unwrap()).unwrap();
    let rejected = Command::new(recovery).arg("--restore-install")
        .args([&stage, &installed, &profile]).output().unwrap();
    assert!(!rejected.status.success(), "invalid recovery identity must prevent rollback");
    assert_eq!(fs::read(installed.join("resource")).unwrap(), b"new resource");
    assert_eq!(fs::read(candidate.join("resource")).unwrap(), b"old resource");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    for version in [serde_json::json!(2), serde_json::Value::Null, serde_json::json!("1")] {
        let mut future = journal.clone();
        future["format_version"] = version;
        fs::write(&journal_path, serde_json::to_vec(&future).unwrap()).unwrap();
        let rejected = Command::new(recovery).arg("--restore-install")
            .args([&stage, &installed, &profile]).output().unwrap();
        assert!(!rejected.status.success(), "unknown journal format must not be restored");
        assert_eq!(fs::read(installed.join("resource")).unwrap(), b"new resource");
        assert_eq!(fs::read(candidate.join("resource")).unwrap(), b"old resource");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    }
    let mut legacy = journal.clone();
    legacy.as_object_mut().unwrap().remove("format_version");
    fs::write(&journal_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let inspected = Command::new(recovery).arg("--inspect-install")
        .args([&stage, &installed]).output().unwrap();
    assert!(inspected.status.success(), "legacy journal must remain readable");
    let backup = parent.join(".videodock-backup.fixture");
    fs::rename(&stage, &backup).unwrap();
    let other_pending = parent.join(".videodock-install.other");
    fs::create_dir(&other_pending).unwrap();
    fs::write(other_pending.join("keep"), b"other recovery").unwrap();
    let rejected = Command::new(recovery).arg("--restore-install")
        .args([&backup, &installed, &profile]).output().unwrap();
    assert!(!rejected.status.success(), "another pending installation must prevent rollback");
    assert_eq!(fs::read(other_pending.join("keep")).unwrap(), b"other recovery");
    assert_eq!(fs::read(backup.join("videodock/resource")).unwrap(), b"old resource");
    fs::remove_file(other_pending.join("keep")).unwrap();
    fs::remove_dir(&other_pending).unwrap();
    fs::write(profile.join("state.sqlite"), b"newer history").unwrap();
    let rejected = Command::new(recovery).arg("--restore-install")
        .args([&backup, &installed, &profile]).output().unwrap();
    assert!(!rejected.status.success(), "changed profile must prevent backup rollback");
    assert_eq!(fs::read(installed.join("resource")).unwrap(), b"new resource");
    assert_eq!(fs::read(backup.join("videodock/resource")).unwrap(), b"old resource");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"newer history");
    fs::write(profile.join("state.sqlite"), b"history").unwrap();
    let restored = Command::new(recovery).arg("--restore-install")
        .args([&backup, &installed, &profile]).output().unwrap();
    assert!(restored.status.success(), "{}", String::from_utf8_lossy(&restored.stderr));
    assert_eq!(fs::read(installed.join("resource")).unwrap(), b"old resource");
    assert_eq!(fs::read(parent.join(".videodock-restored.fixture/videodock/resource")).unwrap(), b"new resource");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    let retry = Command::new(recovery).arg("--restore-install")
        .args([&backup, &installed, &profile]).output().unwrap();
    assert!(retry.status.success(), "{}", String::from_utf8_lossy(&retry.stderr));
}

fn wait_for_file(path: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !path.exists() {
        assert!(std::time::Instant::now() < deadline, "timeout waiting for {}", path.display());
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn matching_external_helper_restores_when_independent_copy_is_missing() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join(".local/lib");
    let installed = parent.join("videodock");
    let stage = parent.join(".videodock-install.missing-helper");
    let candidate = stage.join("videodock");
    let profile = temp.path().join("profile");
    fs::create_dir_all(&installed).unwrap();
    fs::create_dir(&stage).unwrap();
    fs::set_permissions(&stage, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(&candidate).unwrap();
    fs::create_dir(&profile).unwrap();
    fs::write(profile.join("state.sqlite"), b"history").unwrap();
    fs::write(installed.join("videodock"), b"old version").unwrap();
    fs::write(candidate.join("videodock"), b"new version").unwrap();
    let recovery_override = std::env::var_os("VIDEODOCK_TEST_RECOVERY");
    let recovery = recovery_override.as_deref().map(Path::new)
        .unwrap_or(Path::new(env!("CARGO_BIN_EXE_videodock-recover")));
    stage_journal_recovery(&parent, recovery);
    let prepared = Command::new("sh").arg("-c").arg(
        "exec 9< \"$1\"; flock -n 9 || exit; exec 6<> \"$2/state.lock\"; flock -n 6 || exit; \
         \"$3\" --prepare-install \"$4\" \"$5\" \"$2\" || exit; \
         mv --exchange -T \"$4/videodock\" \"$5\""
    ).arg("prepare").args([&parent, &profile, recovery, &stage, &installed])
        .output().unwrap();
    assert!(prepared.status.success(), "{}", String::from_utf8_lossy(&prepared.stderr));
    let digest = sha(&fs::read(recovery).unwrap());
    let independent = parent.join("videodock-recovery").join(digest).join("videodock-recover");
    fs::remove_file(independent).unwrap();
    let restored = Command::new(recovery).arg("--restore-install")
        .args([&stage, &installed, &profile]).output().unwrap();
    assert!(restored.status.success(), "{}", String::from_utf8_lossy(&restored.stderr));
    assert_eq!(fs::read(installed.join("videodock")).unwrap(), b"old version");
    assert_eq!(fs::read(parent.join(".videodock-restored.missing-helper/videodock/videodock")).unwrap(), b"new version");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
}

#[test]
fn launch_finishes_confirmed_update_without_rolling_back_new_history() {
    check_confirmed_launch(false, None);
}

#[test]
#[ignore = "requires strace and ptrace"]
fn confirmed_install_retries_after_rename_and_sync_errors() {
    check_confirmed_launch(true, None);
}

#[test]
#[ignore = "requires strace and ptrace"]
fn confirmed_install_retries_after_recovery_is_killed() {
    for point in [1, 2] {
        check_confirmed_launch(false, Some(point));
    }
}

fn check_confirmed_launch(inject_failures: bool, kill_at_fsync: Option<u8>) {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join(".local/lib");
    let installed = parent.join("videodock");
    let stage = parent.join(".videodock-install.confirmed");
    let candidate = stage.join("videodock");
    let profile = temp.path().join("profile");
    fs::create_dir_all(&installed).unwrap();
    fs::create_dir(&stage).unwrap();
    fs::set_permissions(&stage, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(&candidate).unwrap();
    fs::create_dir(&profile).unwrap();
    fs::write(profile.join("history"), b"old history").unwrap();
    let old = b"#!/bin/sh\nexit 0\n";
    let new = b"#!/bin/sh\nprintf candidate > \"$VIDEODOCK_DATA_DIR/started\"\n";
    fs::write(installed.join("videodock"), old).unwrap();
    fs::write(candidate.join("videodock"), new).unwrap();
    for directory in [&installed, &candidate] {
        fs::set_permissions(directory.join("videodock"), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    stage_journal_recovery(&parent, Path::new(recovery));
    let prepared = Command::new("sh").arg("-c").arg(
        "exec 9< \"$1\"; flock -n 9 || exit; exec 6<> \"$2/state.lock\"; flock -n 6 || exit; \
         \"$3\" --prepare-install \"$4\" \"$5\" \"$2\" || exit; \
         mv --exchange -T \"$4/videodock\" \"$5\""
    ).arg("prepare").args([&parent, &profile, Path::new(recovery), &stage, &installed])
        .output().unwrap();
    assert!(prepared.status.success(), "{}", String::from_utf8_lossy(&prepared.stderr));
    fs::write(profile.join("history"), b"new history").unwrap();
    let marker = stage.join("committed");
    fs::write(&marker, b"invalid").unwrap();
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
    let launch = || Command::new(recovery).arg("--launch")
        .args([&installed.join("videodock"), &profile]).output().unwrap();
    assert!(!launch().status.success());
    assert!(stage.exists() && !profile.join("started").exists());
    fs::write(&marker, sha(&fs::read(stage.join("installation.json")).unwrap())).unwrap();
    let other_recovery = temp.path().join("different-recovery");
    let mut bytes = fs::read(recovery).unwrap();
    bytes.push(0);
    fs::write(&other_recovery, bytes).unwrap();
    fs::set_permissions(&other_recovery, fs::Permissions::from_mode(0o700)).unwrap();
    let independent = parent.join("videodock-recovery")
        .join(sha(&fs::read(recovery).unwrap())).join("videodock-recover");
    let held = temp.path().join("held-recovery");
    fs::rename(&independent, &held).unwrap();
    let rejected = Command::new(&other_recovery).arg("--launch")
        .args([&installed.join("videodock"), &profile]).output().unwrap();
    assert!(!rejected.status.success());
    assert!(stage.is_dir() && !profile.join("started").exists());
    assert_eq!(fs::read(installed.join("videodock")).unwrap(), new);
    assert_eq!(fs::read(candidate.join("videodock")).unwrap(), old);
    assert_eq!(fs::read(profile.join("history")).unwrap(), b"new history");
    fs::rename(&held, &independent).unwrap();
    let backup = parent.join(".videodock-backup.confirmed");
    fs::create_dir(&backup).unwrap();
    fs::write(backup.join("keep"), b"existing backup").unwrap();
    assert!(!launch().status.success());
    assert_eq!(fs::read(backup.join("keep")).unwrap(), b"existing backup");
    assert!(stage.exists() && !profile.join("started").exists());
    fs::remove_file(backup.join("keep")).unwrap();
    fs::remove_dir(&backup).unwrap();
    let profile_lock = fs::OpenOptions::new().read(true).write(true)
        .open(profile.join("state.lock")).unwrap();
    profile_lock.try_lock().unwrap();
    assert!(!launch().status.success());
    assert!(stage.exists() && !profile.join("started").exists());
    drop(profile_lock);
    fs::write(installed.join("videodock"), b"modified candidate").unwrap();
    assert!(!launch().status.success());
    assert!(stage.exists() && !profile.join("started").exists());
    fs::write(installed.join("videodock"), new).unwrap();
    if inject_failures {
        for fault in ["fsync:error=EIO:when=1", "renameat2:error=EIO:when=1", "fsync:error=EIO:when=2"] {
            let output = Command::new("strace")
                .args(["-e", "trace=fsync,renameat2", "-e", &format!("inject={fault}"), recovery, "--launch"])
                .args([&installed.join("videodock"), &profile]).output().unwrap();
            let trace = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success() && trace.contains("EIO") && trace.contains("INJECTED"),
                "{fault}: {trace}");
            assert_eq!(fs::read(profile.join("history")).unwrap(), b"new history");
            assert_eq!(fs::read(installed.join("videodock")).unwrap(), new);
            assert!(!profile.join("started").exists());
            if fault == "fsync:error=EIO:when=2" {
                assert!(!stage.exists() && backup.exists(), "{trace}");
            } else {
                assert!(stage.exists() && !backup.exists(), "{trace}");
                assert_eq!(fs::read(stage.join("videodock/videodock")).unwrap(), old);
            }
        }
    }
    if let Some(point) = kill_at_fsync {
        let output = Command::new("strace")
            .args(["-e", "trace=fsync,renameat2", "-e",
                &format!("inject=fsync:signal=SIGKILL:when={point}"), recovery, "--launch"])
            .args([&installed.join("videodock"), &profile]).output().unwrap();
        let trace = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && trace.contains("killed by SIGKILL")
            && trace.matches("fsync(").count() == usize::from(point),
            "fsync {point}: {trace}");
        assert_eq!(fs::read(profile.join("history")).unwrap(), b"new history");
        assert_eq!(fs::read(installed.join("videodock")).unwrap(), new);
        assert!(!profile.join("started").exists());
        if point == 1 {
            assert!(stage.exists() && !backup.exists(), "{trace}");
            assert_eq!(fs::read(stage.join("videodock/videodock")).unwrap(), old);
        } else {
            assert!(!stage.exists() && backup.exists(), "{trace}");
            assert_eq!(fs::read(backup.join("videodock/videodock")).unwrap(), old);
        }
    }
    let _ = launch();
    assert_eq!(fs::read(profile.join("started")).unwrap(), b"candidate");
    assert_eq!(fs::read(profile.join("history")).unwrap(), b"new history");
    assert_eq!(fs::read(installed.join("videodock")).unwrap(), new);
    assert_eq!(fs::read(backup.join("videodock/videodock")).unwrap(), old);
    assert!(!stage.exists());
}

#[test]
fn launch_restores_interrupted_manual_install_before_starting_previous_version() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join(".local/lib");
    let installed = parent.join("videodock");
    let stage = parent.join(".videodock-install.fixture");
    let candidate = stage.join("videodock");
    let profile = temp.path().join("profile");
    fs::create_dir_all(&installed).unwrap();
    fs::create_dir(&stage).unwrap();
    fs::set_permissions(&stage, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(&candidate).unwrap();
    fs::create_dir(&profile).unwrap();
    fs::write(profile.join("state.sqlite"), b"history").unwrap();
    let previous = b"#!/bin/sh\nprintf old > \"$VIDEODOCK_DATA_DIR/started\"\n";
    fs::write(installed.join("videodock"), previous).unwrap();
    fs::write(candidate.join("videodock"),
        b"#!/bin/sh\nprintf candidate > \"$VIDEODOCK_DATA_DIR/started\"\n").unwrap();
    for directory in [&installed, &candidate] {
        fs::set_permissions(directory.join("videodock"), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    let digest = sha(&fs::read(recovery).unwrap());
    let root = parent.join("videodock-recovery");
    let version = root.join(&digest);
    fs::create_dir(&root).unwrap();
    fs::create_dir(&version).unwrap();
    for path in [&root, &version] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let saved = version.join("videodock-recover");
    fs::copy(recovery, &saved).unwrap();
    fs::set_permissions(&saved, fs::Permissions::from_mode(0o755)).unwrap();
    let prepared = Command::new("sh").arg("-c").arg(
        "exec 9< \"$1\"; flock -n 9 || exit; exec 6<> \"$2/state.lock\"; flock -n 6 || exit; \
         \"$3\" --prepare-install \"$4\" \"$5\" \"$2\" || exit; \
         mv --exchange -T \"$4/videodock\" \"$5\""
    ).arg("prepare").args([&parent, &profile, Path::new(recovery), &stage, &installed])
        .output().unwrap();
    assert!(prepared.status.success(), "{}", String::from_utf8_lossy(&prepared.stderr));
    let other = parent.join(".videodock-install.other");
    fs::create_dir(&other).unwrap();
    let rejected = Command::new(recovery).arg("--launch")
        .args([&installed.join("videodock"), &profile]).output().unwrap();
    assert!(!rejected.status.success());
    assert!(stage.is_dir() && other.is_dir() && !profile.join("started").exists());
    fs::remove_dir(&other).unwrap();
    fs::write(profile.join("state.sqlite"), b"new history").unwrap();
    let rejected = Command::new(recovery).arg("--launch")
        .args([&installed.join("videodock"), &profile]).output().unwrap();
    assert!(!rejected.status.success());
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
    assert!(stage.is_dir() && !profile.join("started").exists());
    fs::write(profile.join("state.sqlite"), b"history").unwrap();
    let other_recovery = temp.path().join("different-recovery");
    let mut bytes = fs::read(recovery).unwrap();
    bytes.push(0);
    fs::write(&other_recovery, &bytes).unwrap();
    fs::set_permissions(&other_recovery, fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_file(&saved).unwrap();
    let launch = || Command::new(&other_recovery).arg("--launch")
        .args([&installed.join("videodock"), &profile]).output().unwrap();
    let rejected = launch();
    assert!(!rejected.status.success());
    assert!(stage.is_dir() && !profile.join("started").exists());
    let marker = version.join("install-v1-strict-bound");
    let held_marker = version.join("held-marker");
    fs::rename(&marker, &held_marker).unwrap();
    fs::copy(recovery, &saved).unwrap();
    fs::set_permissions(&saved, fs::Permissions::from_mode(0o755)).unwrap();
    let rejected = launch();
    assert!(!rejected.status.success());
    assert!(stage.is_dir() && !profile.join("started").exists());
    fs::rename(&held_marker, &marker).unwrap();
    fs::write(&saved, b"corrupted").unwrap();
    fs::set_permissions(&saved, fs::Permissions::from_mode(0o755)).unwrap();
    let rejected = launch();
    assert!(!rejected.status.success());
    assert!(stage.is_dir() && !profile.join("started").exists());
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    fs::copy(recovery, &saved).unwrap();
    fs::set_permissions(&saved, fs::Permissions::from_mode(0o755)).unwrap();
    let marker_contents = fs::read(&marker).unwrap();
    fs::write(&marker, b"unsupported").unwrap();
    assert!(!launch().status.success());
    assert!(stage.is_dir() && !profile.join("started").exists());
    fs::write(&marker, marker_contents).unwrap();
    let journal_path = stage.join("installation.json");
    let journal_bytes = fs::read(&journal_path).unwrap();
    let mut future: serde_json::Value = serde_json::from_slice(&journal_bytes).unwrap();
    future["format_version"] = serde_json::json!(2);
    fs::write(&journal_path, serde_json::to_vec(&future).unwrap()).unwrap();
    assert!(!launch().status.success());
    assert!(stage.is_dir() && !profile.join("started").exists());
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    fs::write(&journal_path, journal_bytes).unwrap();
    let launched = launch();
    // The previous version deliberately lacks the new launch acknowledgement protocol.
    assert!(!launched.status.success());
    assert!(profile.join("started").exists(), "selected recovery did not launch the previous version: {}",
        String::from_utf8_lossy(&launched.stderr));
    assert_eq!(fs::read(profile.join("started")).unwrap(), b"old",
        "launcher ran the uncommitted candidate instead of restoring the previous version");
    assert_eq!(fs::read(installed.join("videodock")).unwrap(), previous);
    assert!(!stage.exists());
    assert!(parent.join(".videodock-restored.fixture/videodock/videodock").is_file());
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
}

#[test]
fn inspect_interrupted_install_identifies_equal_binaries_and_refuses_tampering() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join(".local/lib");
    fs::create_dir_all(&parent).unwrap();
    let installed = parent.join("videodock");
    let stage = parent.join(".videodock-install.fixture");
    let candidate = stage.join("videodock");
    fs::create_dir(&installed).unwrap();
    fs::create_dir(&stage).unwrap();
    fs::set_permissions(&stage, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(&candidate).unwrap();
    fs::write(installed.join("videodock"), b"same executable").unwrap();
    fs::write(candidate.join("videodock"), b"same executable").unwrap();
    let journal = stage.join("installation.json");
    fs::write(&journal, serde_json::to_vec(&serde_json::json!({
        "previous_sha256": sha(b"same executable"),
        "candidate_sha256": sha(b"same executable"),
        "previous_dir_inode": fs::metadata(&installed).unwrap().ino().to_string(),
        "candidate_dir_inode": fs::metadata(&candidate).unwrap().ino().to_string(),
    })).unwrap()).unwrap();
    fs::set_permissions(&journal, fs::Permissions::from_mode(0o600)).unwrap();
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    let inspect = || Command::new(recovery).arg("--inspect-install").args([&stage, &installed])
        .output().unwrap();
    let before = inspect();
    assert!(before.status.success(), "{}", String::from_utf8_lossy(&before.stderr));
    let state: serde_json::Value = serde_json::from_slice(&before.stdout).unwrap();
    assert_eq!(state["phase"], "before-exchange");
    let temporary = parent.join("swap");
    fs::rename(&installed, &temporary).unwrap();
    fs::rename(&candidate, &installed).unwrap();
    fs::rename(&temporary, &candidate).unwrap();
    let after = inspect();
    assert!(after.status.success(), "{}", String::from_utf8_lossy(&after.stderr));
    let state: serde_json::Value = serde_json::from_slice(&after.stdout).unwrap();
    assert_eq!(state["phase"], "after-exchange");
    fs::write(candidate.join("videodock"), b"tampered").unwrap();
    assert!(!inspect().status.success());
    assert_eq!(fs::read(candidate.join("videodock")).unwrap(), b"tampered");
    assert_eq!(fs::read(installed.join("videodock")).unwrap(), b"same executable");
    fs::write(candidate.join("videodock"), b"same executable").unwrap();
    let lock = fs::File::open(&parent).unwrap();
    lock.try_lock().unwrap();
    assert!(!inspect().status.success(), "inspection ignored a running installer");
    lock.unlock().unwrap();
    fs::rename(&journal, stage.join("saved-journal")).unwrap();
    std::os::unix::fs::symlink(stage.join("saved-journal"), &journal).unwrap();
    assert!(!inspect().status.success(), "inspection accepted a symlink journal");
    assert_eq!(fs::read(installed.join("videodock")).unwrap(), b"same executable");
}

#[test]
fn restore_interrupted_install_preserves_changed_profile_before_exchange() {
    for exchanged in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let (snapshot, _, profile) = fixture(temp.path());
        let parent = temp.path().join(".local/lib");
        fs::create_dir_all(&parent).unwrap();
        let installed = parent.join("videodock");
        let stage = parent.join(".videodock-install.fixture");
        let candidate = stage.join("videodock");
        fs::create_dir(&installed).unwrap();
        fs::create_dir(&stage).unwrap();
        fs::set_permissions(&stage, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(&candidate).unwrap();
        fs::rename(snapshot.join("profile"), stage.join("profile")).unwrap();
        fs::rename(snapshot.join("profile-manifest.json"), stage.join("profile-manifest.json")).unwrap();
        fs::copy("/usr/bin/sleep", installed.join("videodock")).unwrap();
        let old_binary = fs::read(installed.join("videodock")).unwrap();
        fs::write(installed.join("resource"), b"old resource").unwrap();
        fs::write(candidate.join("videodock"), b"new executable").unwrap();
        fs::write(candidate.join("resource"), b"new resource").unwrap();
        let journal = stage.join("installation.json");
        fs::write(&journal, serde_json::to_vec(&serde_json::json!({
            "previous_sha256": sha(&old_binary),
            "candidate_sha256": sha(b"new executable"),
            "previous_dir_inode": fs::metadata(&installed).unwrap().ino().to_string(),
            "candidate_dir_inode": fs::metadata(&candidate).unwrap().ino().to_string(),
            "profile": profile,
            "previous_tree_sha256": fixture_tree_sha(&installed),
            "candidate_tree_sha256": fixture_tree_sha(&candidate),
        })).unwrap()).unwrap();
        fs::set_permissions(&journal, fs::Permissions::from_mode(0o600)).unwrap();
        if exchanged {
            let temporary = parent.join("swap");
            fs::rename(&installed, &temporary).unwrap();
            fs::rename(&candidate, &installed).unwrap();
            fs::rename(&temporary, &candidate).unwrap();
        }
        let recovery = env!("CARGO_BIN_EXE_videodock-recover");
        let restore = || Command::new(recovery).arg("--restore-install")
            .args([&stage, &installed, &profile]).output().unwrap();
        let old_path = if exchanged { &candidate } else { &installed };
        fs::write(old_path.join("resource"), b"corrupted resource").unwrap();
        assert!(!restore().status.success(), "changed old resources must prevent rollback");
        fs::write(old_path.join("resource"), b"old resource").unwrap();
        let new_path = if exchanged { &installed } else { &candidate };
        fs::write(new_path.join("resource"), b"corrupted resource").unwrap();
        assert!(!restore().status.success(), "changed new resources must prevent rollback");
        if exchanged {
            let export = parent.join("recovery-export");
            let run_export = |target: &Path| Command::new(recovery).arg("--export-install-previous")
                .args([&stage, &installed, &profile, target]).output().unwrap();
            let occupied = parent.join("occupied");
            fs::create_dir(&occupied).unwrap();
            fs::write(occupied.join("keep"), b"unrelated").unwrap();
            assert!(!run_export(&occupied).status.success());
            assert_eq!(fs::read(occupied.join("keep")).unwrap(), b"unrelated");
            fs::write(old_path.join("resource"), b"corrupted old resource").unwrap();
            assert!(!run_export(&export).status.success());
            assert!(!export.exists());
            fs::write(old_path.join("resource"), b"old resource").unwrap();
            let profile_lock = fs::OpenOptions::new().read(true).write(true).create(true)
                .truncate(false).open(profile.join("state.lock")).unwrap();
            profile_lock.try_lock().unwrap();
            assert!(!run_export(&export).status.success());
            assert!(!export.exists());
            profile_lock.unlock().unwrap();
            fs::remove_file(new_path.join("videodock")).unwrap();
            fs::write(profile.join("state.sqlite"), b"newer history").unwrap();
            let output = run_export(&export);
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            assert_eq!(fs::metadata(&export).unwrap().mode() & 0o777, 0o700);
            assert_eq!(fs::read(export.join("application/resource")).unwrap(), b"old resource");
            assert_eq!(fs::read(export.join("application/videodock")).unwrap(), old_binary);
            assert_eq!(fs::read(export.join("profile/state.sqlite")).unwrap(), b"history");
            assert_eq!(fs::read(new_path.join("resource")).unwrap(), b"corrupted resource");
            assert!(!new_path.join("videodock").exists());
            assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"newer history");
            let retry = run_export(&export);
            assert!(retry.status.success(), "matching export must be retryable: {}; dir={:o}, marker={:o}",
                String::from_utf8_lossy(&retry.stderr), fs::metadata(&export).unwrap().mode() & 0o777,
                fs::metadata(export.join(".videodock-export")).unwrap().mode() & 0o777);
            fs::write(export.join("application/resource"), b"changed export").unwrap();
            assert!(!run_export(&export).status.success(), "changed export must not be overwritten");
            assert_eq!(fs::read(export.join("application/resource")).unwrap(), b"changed export");
            fs::write(new_path.join("videodock"), b"new executable").unwrap();
            fs::write(profile.join("state.sqlite"), b"history").unwrap();
        }
        fs::write(new_path.join("resource"), b"new resource").unwrap();
        let running_path = if exchanged { &candidate } else { &installed };
        let mut running = Command::new(running_path.join("videodock")).arg("30").spawn().unwrap();
        assert!(!restore().status.success(), "running old binary must prevent rollback");
        assert!(running.try_wait().unwrap().is_none());
        running.kill().unwrap();
        running.wait().unwrap();
        let journal_contents = fs::read(&journal).unwrap();
        let mut old_journal: serde_json::Value = serde_json::from_slice(&journal_contents).unwrap();
        old_journal.as_object_mut().unwrap().remove("profile");
        fs::write(&journal, serde_json::to_vec(&old_journal).unwrap()).unwrap();
        assert!(!restore().status.success(), "old journal without profile must be refused");
        let mut no_tree: serde_json::Value = serde_json::from_slice(&journal_contents).unwrap();
        no_tree.as_object_mut().unwrap().remove("previous_tree_sha256");
        fs::write(&journal, serde_json::to_vec(&no_tree).unwrap()).unwrap();
        assert!(!restore().status.success(), "journal without complete tree hashes must be refused");
        fs::write(&journal, journal_contents).unwrap();
        let profile_lock = fs::OpenOptions::new().read(true).write(true).create(true)
            .truncate(false).open(profile.join("state.lock")).unwrap();
        profile_lock.try_lock().unwrap();
        assert!(!restore().status.success(), "busy profile must be refused");
        profile_lock.unlock().unwrap();
        let retained = parent.join(".videodock-restored.fixture");
        fs::create_dir(&retained).unwrap();
        fs::write(retained.join("keep"), b"do not overwrite").unwrap();
        assert!(!restore().status.success(), "occupied archive must be refused");
        assert_eq!(fs::read(retained.join("keep")).unwrap(), b"do not overwrite");
        fs::remove_file(retained.join("keep")).unwrap();
        fs::remove_dir(&retained).unwrap();
        fs::write(profile.join("state.sqlite"), b"changed history").unwrap();
        if exchanged {
            let refusal = restore();
            assert!(!refusal.status.success(), "changed profile must prevent rollback");
            assert!(stage.exists());
            assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"changed history");
            fs::write(profile.join("state.sqlite"), b"history").unwrap();
        }
        let result = restore();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        assert!(!stage.exists());
        assert_eq!(fs::read(installed.join("videodock")).unwrap(), old_binary);
        assert_eq!(fs::read(installed.join("resource")).unwrap(), b"old resource");
        assert_eq!(fs::read(retained.join("videodock/videodock")).unwrap(), b"new executable");
        assert_eq!(fs::read(retained.join("videodock/resource")).unwrap(), b"new resource");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(),
            if exchanged { b"history".as_slice() } else { b"changed history".as_slice() });
        let retry = restore();
        assert!(retry.status.success(), "{}", String::from_utf8_lossy(&retry.stderr));
    }
}

#[test]
#[ignore = "requires strace and ptrace"]
fn restore_install_retries_after_exchange_archive_and_sync_failures() {
    use std::os::unix::process::ExitStatusExt;
    for (from_backup, injection) in [
        (false, "renameat2:error=ENOSPC:when=1"),
        (false, "renameat2:error=ENOSPC:when=2"),
        (false, "renameat2:signal=SIGKILL:when=2"),
        (true, "renameat2:error=ENOSPC:when=1"),
        (true, "renameat2:error=ENOSPC:when=2"),
        (true, "renameat2:error=ENOSPC:when=3"),
        (true, "renameat2:signal=SIGKILL:when=2"),
        (true, "renameat2:signal=SIGKILL:when=3"),
        (false, "fsync:error=EIO:when=1"),
        (false, "fsync:error=EIO:when=2"),
        (false, "fsync:error=EIO:when=3"),
        (false, "fsync:signal=SIGKILL:when=1"),
        (false, "fsync:signal=SIGKILL:when=2"),
        (false, "fsync:signal=SIGKILL:when=3"),
        (true, "fsync:error=EIO:when=1"),
        (true, "fsync:error=EIO:when=2"),
        (true, "fsync:error=EIO:when=3"),
        (true, "fsync:error=EIO:when=4"),
        (true, "fsync:signal=SIGKILL:when=1"),
        (true, "fsync:signal=SIGKILL:when=2"),
        (true, "fsync:signal=SIGKILL:when=3"),
        (true, "fsync:signal=SIGKILL:when=4"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let (snapshot, _, profile) = fixture(temp.path());
        let parent = temp.path().join(".local/lib");
        fs::create_dir_all(&parent).unwrap();
        let installed = parent.join("videodock");
        let stage = parent.join(".videodock-install.fixture");
        let candidate = stage.join("videodock");
        fs::create_dir(&installed).unwrap();
        fs::create_dir(&stage).unwrap();
        fs::set_permissions(&stage, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(&candidate).unwrap();
        fs::rename(snapshot.join("profile"), stage.join("profile")).unwrap();
        fs::rename(snapshot.join("profile-manifest.json"), stage.join("profile-manifest.json")).unwrap();
        fs::write(installed.join("videodock"), b"old executable").unwrap();
        fs::write(installed.join("resource"), b"old resource").unwrap();
        fs::write(candidate.join("videodock"), b"new executable").unwrap();
        fs::write(candidate.join("resource"), b"new resource").unwrap();
        let journal = stage.join("installation.json");
        fs::write(&journal, serde_json::to_vec(&serde_json::json!({
            "previous_sha256": sha(b"old executable"),
            "candidate_sha256": sha(b"new executable"),
            "previous_dir_inode": fs::metadata(&installed).unwrap().ino().to_string(),
            "candidate_dir_inode": fs::metadata(&candidate).unwrap().ino().to_string(),
            "profile": profile,
            "previous_tree_sha256": fixture_tree_sha(&installed),
            "candidate_tree_sha256": fixture_tree_sha(&candidate),
        })).unwrap()).unwrap();
        fs::set_permissions(&journal, fs::Permissions::from_mode(0o600)).unwrap();
        let swap = parent.join("swap");
        fs::rename(&installed, &swap).unwrap();
        fs::rename(&candidate, &installed).unwrap();
        fs::rename(&swap, &candidate).unwrap();
        let source = if from_backup {
            let backup = parent.join(".videodock-backup.fixture");
            fs::rename(&stage, &backup).unwrap();
            backup
        } else {
            stage.clone()
        };
        let recovery = env!("CARGO_BIN_EXE_videodock-recover");
        let result = Command::new("strace")
            .args(["-e", "trace=renameat2,fsync", "-e", &format!("inject={injection}"), recovery, "--restore-install"])
            .args([&source, &installed, &profile]).output().unwrap();
        assert!(!result.status.success(), "{injection}: injection did not interrupt recovery");
        if injection.contains("SIGKILL") {
            assert!(result.status.signal() == Some(libc::SIGKILL) || result.status.code() == Some(137),
                "{injection}: {}", String::from_utf8_lossy(&result.stderr));
        } else {
            let error = if injection.contains("EIO") { "EIO" } else { "ENOSPC" };
            assert!(String::from_utf8_lossy(&result.stderr).contains(error), "{injection}: {}",
                String::from_utf8_lossy(&result.stderr));
        }
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
        let retry = Command::new(recovery).arg("--restore-install")
            .args([&source, &installed, &profile]).output().unwrap();
        assert!(retry.status.success(), "{injection}: {}", String::from_utf8_lossy(&retry.stderr));
        let retained = parent.join(".videodock-restored.fixture/videodock");
        assert_eq!(fs::read(installed.join("videodock")).unwrap(), b"old executable");
        assert_eq!(fs::read(installed.join("resource")).unwrap(), b"old resource");
        assert_eq!(fs::read(retained.join("videodock")).unwrap(), b"new executable");
        assert_eq!(fs::read(retained.join("resource")).unwrap(), b"new resource");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    }
}

fn fixture(root: &Path) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let stage = root.join(".videodock-update-fixture");
    let installed = root.join("videodock");
    let profile = root.join("profile");
    fs::create_dir(&stage).unwrap();
    fs::set_permissions(&stage, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(&profile).unwrap();
    fs::create_dir(stage.join("profile")).unwrap();
    fs::write(profile.join("state.sqlite"), b"history").unwrap();
    fs::copy(profile.join("state.sqlite"), stage.join("profile/state.sqlite")).unwrap();
    fs::write(stage.join("previous"), b"old executable").unwrap();
    fs::write(&installed, b"unexecutable candidate").unwrap();
    fs::set_permissions(&installed, fs::Permissions::from_mode(0o600)).unwrap();
    let mut digest = Sha256::new();
    digest.update(0u64.to_le_bytes());
    digest.update((fs::metadata(stage.join("profile")).unwrap().permissions().mode() & 0o7777).to_le_bytes());
    digest.update(b"D");
    digest.update(12u64.to_le_bytes());
    digest.update(b"state.sqlite");
    digest.update((fs::metadata(stage.join("profile/state.sqlite")).unwrap().permissions().mode() & 0o7777).to_le_bytes());
    digest.update(b"F");
    digest.update(7u64.to_le_bytes());
    digest.update(b"history");
    fs::write(stage.join("profile-manifest.json"), serde_json::to_vec(&serde_json::json!({
        "files": [true, false, false, false],
        "browser": false,
        "staging": false,
        "staging_complete": true,
        "profile_complete": true,
        "sha256": format!("{:x}", digest.finalize())
    })).unwrap()).unwrap();
    let journal = stage.join("transaction.json");
    fs::write(&journal, serde_json::to_vec(&serde_json::json!({
        "installed": installed,
        "profile": profile,
        "previous_sha256": sha(b"old executable"),
        "candidate_sha256": sha(b"unexecutable candidate"),
        "archive_sha256": "0".repeat(64)
    })).unwrap()).unwrap();
    fs::set_permissions(journal, fs::Permissions::from_mode(0o600)).unwrap();
    (stage, installed, profile)
}

#[test]
fn changed_additional_profile_file_is_preserved_and_exported() {
    let temp = tempfile::tempdir().unwrap();
    let (stage, installed, profile) = fixture(temp.path());
    fs::create_dir_all(profile.join("custom/nested")).unwrap();
    fs::write(profile.join("custom/nested/data"), b"new user data").unwrap();
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    let result = Command::new(recovery).args([&stage, &installed, &profile]).output().unwrap();
    assert!(!result.status.success());
    assert_eq!(fs::read(&installed).unwrap(), b"unexecutable candidate");
    assert_eq!(fs::read(stage.join("previous")).unwrap(), b"old executable");
    assert_eq!(fs::read(profile.join("custom/nested/data")).unwrap(), b"new user data");
    let destination = temp.path().join("export");
    let result = Command::new(recovery).arg("--export-current")
        .args([&stage, &installed, &profile, &destination]).output().unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(fs::read(destination.join("profile/custom/nested/data")).unwrap(), b"new user data");
    assert_eq!(fs::read(profile.join("custom/nested/data")).unwrap(), b"new user data");
}

#[test]
fn recovery_preserves_changed_partial_download_and_refuses_rollback() {
    let temp = tempfile::tempdir().unwrap();
    let (stage, installed, profile) = fixture(temp.path());
    fs::create_dir(profile.join("staging")).unwrap();
    fs::write(profile.join("staging/partial"), b"old partial").unwrap();
    fs::create_dir(stage.join("profile/staging")).unwrap();
    fs::copy(profile.join("staging/partial"), stage.join("profile/staging/partial")).unwrap();
    let snapshot = stage.join("profile");
    let mut digest = Sha256::new();
    for (relative, kind, content) in [
        ("", b'D', None),
        ("staging", b'D', None),
        ("staging/partial", b'F', Some(b"old partial".as_slice())),
        ("state.sqlite", b'F', Some(b"history".as_slice())),
    ] {
        digest.update((relative.len() as u64).to_le_bytes());
        digest.update(relative.as_bytes());
        digest.update((fs::metadata(snapshot.join(relative)).unwrap().permissions().mode() & 0o7777).to_le_bytes());
        digest.update([kind]);
        if let Some(content) = content {
            digest.update((content.len() as u64).to_le_bytes());
            digest.update(content);
        }
    }
    let manifest = stage.join("profile-manifest.json");
    let mut data: serde_json::Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    data["staging"] = true.into();
    data["sha256"] = format!("{:x}", digest.finalize()).into();
    fs::write(manifest, serde_json::to_vec(&data).unwrap()).unwrap();
    fs::write(profile.join("staging/partial"), b"new partial").unwrap();

    let result = Command::new(env!("CARGO_BIN_EXE_videodock-recover"))
        .args([&stage, &installed, &profile]).output().unwrap();
    assert!(!result.status.success());
    assert_eq!(fs::read(&installed).unwrap(), b"unexecutable candidate");
    assert_eq!(fs::read(stage.join("previous")).unwrap(), b"old executable");
    assert_eq!(fs::read(stage.join("profile/staging/partial")).unwrap(), b"old partial");
    assert_eq!(fs::read(profile.join("staging/partial")).unwrap(), b"new partial");
    let preserved = fs::read_dir(&stage).unwrap().map(|entry| entry.unwrap().path())
        .find(|path| path.file_name().unwrap().as_encoded_bytes().starts_with(b"preserved-profile-"))
        .unwrap();
    assert_eq!(fs::read(preserved.join("profile/staging/partial")).unwrap(), b"new partial");
    for (mode, name, expected) in [
        ("--export-previous", "previous-export", b"old partial".as_slice()),
        ("--export-current", "current-export", b"new partial".as_slice()),
    ] {
        let destination = temp.path().join(name);
        let result = Command::new(env!("CARGO_BIN_EXE_videodock-recover"))
            .arg(mode).args([&stage, &installed, &profile, &destination]).output().unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        assert_eq!(fs::read(destination.join("profile/staging/partial")).unwrap(), expected);
    }
}

#[test]
fn exports_current_profile_with_old_binary_without_touching_live_data() {
    let temp = tempfile::tempdir().unwrap();
    let (stage, installed, profile) = fixture(temp.path());
    fs::write(profile.join("state.sqlite"), b"new history").unwrap();
    let destination = temp.path().join("current-profile-recovery");
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    let run = |mode: &str| Command::new(recovery).arg(mode)
        .args([&stage, &installed, &profile, &destination]).output().unwrap();
    let first = run("--export-current");
    assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
    assert_eq!(fs::read(destination.join("videodock")).unwrap(), b"old executable");
    assert_eq!(fs::read(destination.join("profile/state.sqlite")).unwrap(), b"new history");
    assert_eq!(fs::read(stage.join("profile/state.sqlite")).unwrap(), b"history");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
    assert!(run("--export-current").status.success());
    assert!(!run("--export-previous").status.success());
    fs::write(profile.join("state.sqlite"), b"later history").unwrap();
    assert!(!run("--export-current").status.success());
    assert_eq!(fs::read(destination.join("profile/state.sqlite")).unwrap(), b"new history");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"later history");
    assert_eq!(fs::read(&installed).unwrap(), b"unexecutable candidate");
}

#[test]
fn exports_previous_version_and_profile_without_modifying_live_data() {
    let temp = tempfile::tempdir().unwrap();
    let (stage, installed, profile) = fixture(temp.path());
    fs::write(profile.join("state.sqlite"), b"new history").unwrap();
    let destination = temp.path().join("isolated-recovery");
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    let result = Command::new(recovery)
        .arg("--export-previous").args([&stage, &installed, &profile, &destination]).output().unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(fs::read(destination.join("videodock")).unwrap(), b"old executable");
    assert_eq!(fs::read(destination.join("profile/state.sqlite")).unwrap(), b"history");
    assert_eq!(fs::metadata(&destination).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(fs::read(&installed).unwrap(), b"unexecutable candidate");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
    assert_eq!(fs::read(stage.join("previous")).unwrap(), b"old executable");
    let again = Command::new(recovery)
        .arg("--export-previous").args([&stage, &installed, &profile, &destination]).output().unwrap();
    assert!(again.status.success(), "verified recovery must support retry without overwriting");
    assert_eq!(fs::read(destination.join("profile/state.sqlite")).unwrap(), b"history");
    fs::write(destination.join("profile/state.sqlite"), b"edited exported history").unwrap();
    let edited = Command::new(recovery)
        .arg("--export-previous").args([&stage, &installed, &profile, &destination]).output().unwrap();
    assert!(!edited.status.success(), "edited export must not be replaced");
    assert_eq!(fs::read(destination.join("profile/state.sqlite")).unwrap(), b"edited exported history");
}

#[test]
#[ignore = "requires strace and ptrace"]
fn pair_export_retries_after_publication_sync_failure() {
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    let mut sync_number = 0;
    for fault in [None, Some("error=EIO"), Some("signal=SIGKILL")] {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join(".local/lib");
        let installed = parent.join("videodock");
        let stage = parent.join(".videodock-install.fixture");
        let profile = temp.path().join("profile");
        let destination = temp.path().join("export");
        fs::create_dir_all(&installed).unwrap();
        fs::create_dir(&stage).unwrap();
        fs::set_permissions(&stage, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(stage.join("videodock")).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::write(profile.join("state.sqlite"), b"old history").unwrap();
        fs::write(installed.join("videodock"), b"old executable").unwrap();
        fs::write(stage.join("videodock/videodock"), b"candidate").unwrap();
        stage_journal_recovery(&parent, Path::new(recovery));
        let prepared = Command::new("sh").arg("-c").arg(
            "exec 9< \"$1\"; flock -n 9 || exit; exec 6<> \"$2/state.lock\"; flock -n 6 || exit; \
             \"$3\" --prepare-install \"$4\" \"$5\" \"$2\" || exit; \
             mv --exchange -T \"$4/videodock\" \"$5\""
        ).arg("prepare").args([&parent, &profile, Path::new(recovery), &stage, &installed])
            .output().unwrap();
        assert!(prepared.status.success(), "{}", String::from_utf8_lossy(&prepared.stderr));
        fs::write(profile.join("state.sqlite"), b"new history").unwrap();
        let mut command = Command::new("strace");
        command.args(["-e", "trace=fsync,renameat2"]);
        if let Some(fault) = fault {
            command.args(["-e", &format!("inject=fsync:{fault}:when={sync_number}")]);
        }
        let result = command.arg(recovery).arg("--export-install-previous")
            .args([&stage, &installed, &profile, &destination]).output().unwrap();
        let trace = String::from_utf8_lossy(&result.stderr);
        let lines: Vec<_> = trace.lines().collect();
        let rename = lines.iter().position(|line| line.contains("RENAME_NOREPLACE) = 0"))
            .expect("export must be published before the fault");
        assert!(lines[rename + 1..].iter().any(|line| line.starts_with("fsync(")), "{trace}");
        if fault.is_none() {
            assert!(result.status.success(), "{trace}");
            sync_number = lines[..=rename].iter().filter(|line| line.starts_with("fsync(")).count() + 1;
        } else {
            assert!(!result.status.success(), "{trace}");
            assert!(trace.contains("INJECTED") || trace.contains("killed by SIGKILL"), "{trace}");
            let retry = Command::new(recovery).arg("--export-install-previous")
                .args([&stage, &installed, &profile, &destination]).output().unwrap();
            assert!(retry.status.success(), "{}", String::from_utf8_lossy(&retry.stderr));
        }
        assert_eq!(fs::read(destination.join("application/videodock")).unwrap(), b"old executable");
        assert_eq!(fs::read(destination.join("profile/state.sqlite")).unwrap(), b"old history");
        assert_eq!(fs::read(stage.join("videodock/videodock")).unwrap(), b"old executable");
        assert_eq!(fs::read(installed.join("videodock")).unwrap(), b"candidate");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
    }
}

#[test]
#[ignore = "requires strace and ptrace"]
fn interrupted_export_publication_can_be_verified_and_retried() {
    use std::os::unix::process::ExitStatusExt;
    let temp = tempfile::tempdir().unwrap();
    let (stage, installed, profile) = fixture(temp.path());
    fs::write(profile.join("state.sqlite"), b"new history").unwrap();
    let destination = temp.path().join("export");
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    let result = Command::new("strace")
        .args(["-e", "trace=fsync,renameat2", "-e", "inject=fsync:signal=SIGKILL:when=10", recovery, "--export-previous"])
        .args([&stage, &installed, &profile, &destination]).output().unwrap();
    assert!(result.status.signal() == Some(libc::SIGKILL) || result.status.code() == Some(137),
        "{}", String::from_utf8_lossy(&result.stderr));
    assert!(destination.exists(), "test must interrupt after publication");
    assert!(String::from_utf8_lossy(&result.stderr).contains("RENAME_NOREPLACE) = 0"));
    let retry = Command::new(recovery).arg("--export-previous")
        .args([&stage, &installed, &profile, &destination]).output().unwrap();
    assert!(retry.status.success(), "{}", String::from_utf8_lossy(&retry.stderr));
    assert_eq!(fs::read(destination.join("profile/state.sqlite")).unwrap(), b"history");
    assert_eq!(fs::read(stage.join("previous")).unwrap(), b"old executable");
    assert_eq!(fs::read(&installed).unwrap(), b"unexecutable candidate");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
}

#[test]
#[ignore = "requires strace and ptrace"]
fn interrupted_current_export_publication_can_be_verified_and_retried() {
    use std::os::unix::process::ExitStatusExt;
    let temp = tempfile::tempdir().unwrap();
    let (stage, installed, profile) = fixture(temp.path());
    fs::write(profile.join("state.sqlite"), b"new history").unwrap();
    let destination = temp.path().join("export");
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    let result = Command::new("strace")
        .args(["-e", "trace=fsync,renameat2", "-e", "inject=fsync:signal=SIGKILL:when=19", recovery, "--export-current"])
        .args([&stage, &installed, &profile, &destination]).output().unwrap();
    assert!(result.status.signal() == Some(libc::SIGKILL) || result.status.code() == Some(137),
        "{}", String::from_utf8_lossy(&result.stderr));
    let trace = String::from_utf8_lossy(&result.stderr);
    assert!(destination.exists(), "test must interrupt after publication: {trace}");
    assert!(trace.lines().filter(|line| line.contains("RENAME_NOREPLACE) = 0")).count() == 2, "{trace}");
    let retry = Command::new(recovery).arg("--export-current")
        .args([&stage, &installed, &profile, &destination]).output().unwrap();
    assert!(retry.status.success(), "{}", String::from_utf8_lossy(&retry.stderr));
    assert_eq!(fs::read(destination.join("profile/state.sqlite")).unwrap(), b"new history");
    assert_eq!(fs::read(stage.join("profile/state.sqlite")).unwrap(), b"history");
    assert_eq!(fs::read(stage.join("previous")).unwrap(), b"old executable");
    assert_eq!(fs::read(&installed).unwrap(), b"unexecutable candidate");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
}

#[test]
fn export_rejects_busy_profile_corrupt_snapshot_and_symlink_parent() {
    let temp = tempfile::tempdir().unwrap();
    let (stage, installed, profile) = fixture(temp.path());
    let destination = temp.path().join("recovery");
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    let run = |target: &Path| Command::new(recovery).arg("--export-previous")
        .args([stage.as_path(), installed.as_path(), profile.as_path(), target]).output().unwrap();
    let lock = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(profile.join("state.lock")).unwrap();
    lock.try_lock().unwrap();
    assert!(!run(&destination).status.success());
    lock.unlock().unwrap();
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(temp.path(), &link).unwrap();
    assert!(!run(&link.join("recovery")).status.success());
    fs::write(stage.join("profile/state.sqlite"), b"corrupt").unwrap();
    assert!(!run(&destination).status.success());
    assert!(!destination.exists());
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    assert_eq!(fs::read(&installed).unwrap(), b"unexecutable candidate");
}

#[test]
fn independent_recovery_restores_unexecutable_candidate_and_preserves_changed_profile() {
    let temp = tempfile::tempdir().unwrap();
    let (stage, installed, profile) = fixture(temp.path());
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    let lock = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(profile.join("state.lock")).unwrap();
    lock.try_lock().unwrap();
    let busy = Command::new(recovery).args([&stage, &installed, &profile]).output().unwrap();
    assert!(!busy.status.success());
    assert_eq!(fs::read(&installed).unwrap(), b"unexecutable candidate");
    lock.unlock().unwrap();
    drop(lock);
    fs::write(profile.join("state.sqlite"), b"new history").unwrap();
    let refused = Command::new(recovery).args([&stage, &installed, &profile]).output().unwrap();
    assert!(!refused.status.success());
    assert_eq!(fs::read(&installed).unwrap(), b"unexecutable candidate");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
    let saved = || fs::read_dir(&stage).unwrap().map(|entry| entry.unwrap().path())
        .filter(|path| path.file_name().unwrap().as_encoded_bytes().starts_with(b"preserved-profile-"))
        .collect::<Vec<_>>();
    let copies = saved();
    assert_eq!(copies.len(), 1);
    assert_eq!(fs::read(copies[0].join("profile/state.sqlite")).unwrap(), b"new history");
    assert_eq!(fs::read(stage.join("profile/state.sqlite")).unwrap(), b"history");
    assert!(String::from_utf8_lossy(&refused.stderr).contains(&copies[0].display().to_string()));
    assert!(!Command::new(recovery).args([&installed, &profile]).status().unwrap().success());
    assert_eq!(saved().len(), 1);

    fs::write(profile.join("state.sqlite"), b"history").unwrap();
    let result = Command::new(recovery).args([&installed, &profile]).output().unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(fs::read(&installed).unwrap(), b"old executable");
    assert_eq!(fs::read(stage.join("previous")).unwrap(), b"old executable");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    assert!(Command::new(recovery).args([&stage, &installed, &profile]).status().unwrap().success());
    assert!(Command::new(recovery).args([&installed, &profile]).status().unwrap().success());
}

#[test]
fn independent_recovery_quarantines_failed_archive_after_rollback() {
    let temp = tempfile::tempdir().unwrap();
    let (stage, installed, profile) = fixture(temp.path());
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    let run = || Command::new(recovery).args([&installed, &profile]).output().unwrap();
    let first = run();
    assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
    let rejected = profile.join("updates").join(format!("rejected-{}", "0".repeat(64)));
    assert!(rejected.is_file(), "rollback must quarantine the archive before completion");
    let retry = run();
    assert!(retry.status.success(), "{}", String::from_utf8_lossy(&retry.stderr));
    assert!(rejected.is_file(), "repeated discovery must keep the quarantine marker");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    assert_eq!(fs::read(stage.join("previous")).unwrap(), b"old executable");
    assert_eq!(fs::read(&installed).unwrap(), b"old executable");
}

#[test]
fn quarantine_failure_leaves_rollback_pending_and_retryable() {
    let temp = tempfile::tempdir().unwrap();
    let (stage, installed, profile) = fixture(temp.path());
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    let run = || Command::new(recovery).args([&installed, &profile]).output().unwrap();
    fs::write(profile.join("updates"), b"not a directory").unwrap();
    assert!(!run().status.success());
    assert!(!stage.join("rolled-back").exists());
    assert_eq!(fs::read(&installed).unwrap(), b"old executable");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    fs::remove_file(profile.join("updates")).unwrap();
    let retry = run();
    assert!(retry.status.success(), "{}", String::from_utf8_lossy(&retry.stderr));
    assert!(stage.join("rolled-back").is_file());
    assert!(profile.join("updates").join(format!("rejected-{}", "0".repeat(64))).is_file());
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
}

#[test]
fn changed_profile_snapshot_preserves_committed_sqlite_wal_after_process_crash() {
    let temp = tempfile::tempdir().unwrap();
    let (stage, installed, profile) = fixture(temp.path());
    fs::write(profile.join("state.sqlite"), b"").unwrap();
    let mut writer = Command::new("python3")
        .arg("-c")
        .arg(r#"
import os, sqlite3, sys, time
p = sys.argv[1]
c = sqlite3.connect(os.path.join(p, "state.sqlite"))
c.execute("PRAGMA journal_mode=WAL")
c.execute("PRAGMA wal_autocheckpoint=0")
c.execute("CREATE TABLE records(value TEXT)")
c.execute("INSERT INTO records VALUES ('latest committed history')")
c.commit()
open(os.path.join(p, "writer-ready"), "w").close()
time.sleep(15)
"#)
        .arg(&profile).spawn().unwrap();
    wait_for_file(&profile.join("writer-ready"));
    writer.kill().unwrap();
    writer.wait().unwrap();
    assert!(fs::metadata(profile.join("state.sqlite-wal")).unwrap().len() > 0);
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    let result = Command::new(recovery).args([&stage, &installed, &profile]).output().unwrap();
    assert!(!result.status.success());
    let copies = fs::read_dir(&stage).unwrap().map(|entry| entry.unwrap().path())
        .filter(|path| path.file_name().unwrap().as_encoded_bytes().starts_with(b"preserved-profile-"))
        .collect::<Vec<_>>();
    assert_eq!(copies.len(), 1);
    let verify = temp.path().join("sqlite-verification");
    fs::create_dir(&verify).unwrap();
    for name in ["state.sqlite", "state.sqlite-wal", "state.sqlite-shm"] {
        fs::copy(copies[0].join("profile").join(name), verify.join(name)).unwrap();
    }
    let connection = rusqlite::Connection::open(verify.join("state.sqlite")).unwrap();
    let history: String = connection.query_row("SELECT value FROM records", [], |row| row.get(0)).unwrap();
    assert_eq!(history, "latest committed history");
    assert_eq!(fs::read(&installed).unwrap(), b"unexecutable candidate");
    assert_eq!(fs::read(stage.join("previous")).unwrap(), b"old executable");
}

#[test]
#[ignore = "requires strace and ptrace"]
fn failed_quarantine_after_binary_restore_can_be_retried() {
    let temp = tempfile::tempdir().unwrap();
    let (stage, installed, profile) = fixture(temp.path());
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    let result = Command::new("strace")
        .args(["-e", "trace=rename,renameat2", "-e", "inject=renameat2:error=ENOSPC:when=1", recovery])
        .args([&stage, &installed, &profile]).output().unwrap();
    let trace = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success());
    assert!(trace.contains("ENOSPC"), "{trace}");
    assert_eq!(fs::read(&installed).unwrap(), b"old executable");
    assert_eq!(fs::read(stage.join("previous")).unwrap(), b"old executable");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    assert!(!stage.join("rolled-back").exists());
    assert!(!profile.join("updates").join(format!("rejected-{}", "0".repeat(64))).exists());

    let retry = Command::new(recovery).args([&stage, &installed, &profile]).output().unwrap();
    assert!(retry.status.success(), "{}", String::from_utf8_lossy(&retry.stderr));
    assert!(stage.join("rolled-back").is_file());
    assert!(profile.join("updates").join(format!("rejected-{}", "0".repeat(64))).is_file());
    assert_eq!(fs::read(&installed).unwrap(), b"old executable");
    assert_eq!(fs::read(stage.join("previous")).unwrap(), b"old executable");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
}

#[test]
#[ignore = "requires strace and ptrace"]
fn failed_snapshot_publication_preserves_live_data_and_can_be_retried() {
    let temp = tempfile::tempdir().unwrap();
    let (stage, installed, profile) = fixture(temp.path());
    fs::write(profile.join("state.sqlite"), b"new history").unwrap();
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    let result = Command::new("strace")
        .args(["-e", "trace=renameat2", "-e", "inject=renameat2:error=ENOSPC:when=1", recovery])
        .args([&stage, &installed, &profile]).output().unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("ENOSPC"));
    assert_eq!(fs::read(&installed).unwrap(), b"unexecutable candidate");
    assert_eq!(fs::read(stage.join("previous")).unwrap(), b"old executable");
    assert_eq!(fs::read(stage.join("profile/state.sqlite")).unwrap(), b"history");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"new history");
    assert!(!fs::read_dir(&stage).unwrap().any(|entry| entry.unwrap().file_name().as_encoded_bytes()
        .starts_with(b"preserved-profile-")));
    let retry = Command::new(recovery).args([&stage, &installed, &profile]).output().unwrap();
    assert!(!retry.status.success());
    let copies = fs::read_dir(&stage).unwrap().map(|entry| entry.unwrap().path())
        .filter(|path| path.file_name().unwrap().as_encoded_bytes().starts_with(b"preserved-profile-"))
        .collect::<Vec<_>>();
    assert_eq!(copies.len(), 1);
    assert_eq!(fs::read(copies[0].join("profile/state.sqlite")).unwrap(), b"new history");
}

#[test]
fn recovery_refuses_while_installer_holds_parent_directory() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join(".local/lib");
    let installation = parent.join("videodock");
    fs::create_dir_all(&installation).unwrap();
    let (stage, installed, profile) = fixture(&installation);
    let lock = fs::File::open(&parent).unwrap();
    lock.try_lock().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_videodock-recover"))
        .args([&stage, &installed, &profile]).output().unwrap();
    assert!(!result.status.success(), "recovery ran during installation");
    assert_eq!(fs::read(&installed).unwrap(), b"unexecutable candidate");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
}

#[test]
fn recovery_refuses_while_installation_is_locked() {
    let temp = tempfile::tempdir().unwrap();
    let (stage, installed, profile) = fixture(temp.path());
    let lock = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(temp.path().join(".videodock-update.lock")).unwrap();
    fs::set_permissions(temp.path().join(".videodock-update.lock"), fs::Permissions::from_mode(0o600)).unwrap();
    lock.try_lock().unwrap();
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    for args in [vec![&installed, &profile], vec![&stage, &installed, &profile]] {
        let result = Command::new(recovery).args(args).output().unwrap();
        assert!(!result.status.success());
        assert_eq!(fs::read(&installed).unwrap(), b"unexecutable candidate");
        assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    }
}

#[test]
fn recovery_rejects_symlink_installation_lock() {
    let temp = tempfile::tempdir().unwrap();
    let (stage, installed, profile) = fixture(temp.path());
    let target = temp.path().join("other-data");
    fs::write(&target, b"keep").unwrap();
    std::os::unix::fs::symlink(&target, temp.path().join(".videodock-update.lock")).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_videodock-recover"))
        .args([&stage, &installed, &profile]).output().unwrap();
    assert!(!result.status.success());
    assert_eq!(fs::read(&target).unwrap(), b"keep");
    assert_eq!(fs::read(&installed).unwrap(), b"unexecutable candidate");
}

#[test]
fn recovery_alone_does_not_reserve_installation_until_application_launches() {
    let temp = tempfile::tempdir().unwrap();
    let (_, installed, profile) = fixture(temp.path());
    let result = Command::new(env!("CARGO_BIN_EXE_videodock-recover"))
        .args([&installed, &profile]).output().unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));

    let lock = fs::OpenOptions::new().read(true).write(true)
        .open(temp.path().join(".videodock-update.lock")).unwrap();
    lock.try_lock().expect("recovery must not be mistaken for a launch reservation");
    let competing = Command::new(env!("CARGO_BIN_EXE_videodock-recover"))
        .args([&installed, &profile]).output().unwrap();
    assert!(!competing.status.success());
    assert_eq!(fs::read(&installed).unwrap(), b"old executable");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
}

#[test]
fn default_launch_uses_qt_compatible_profile_paths() {
    for case in ["default", "absolute_xdg", "relative_xdg", "override", "symlink"] {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let installation = home.join(".local/lib/videodock");
        fs::create_dir_all(&installation).unwrap();
        let installed = installation.join("videodock");
        fs::write(&installed, br#"#!/usr/bin/python3
import fcntl, os, socket, time
p = os.environ["VIDEODOCK_DATA_DIR"]
lock = open(os.path.join(p, "state.lock"), "w")
fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
open(os.path.join(p, "started"), "w").close()
socket.socket(fileno=int(os.environ["VIDEODOCK_LAUNCH_READY_FD"])).send(b"\x01")
while not os.path.exists(os.path.join(p, "finish")): time.sleep(.01)
open(os.path.join(p, "finished"), "w").close()
"#).unwrap();
        fs::set_permissions(&installed, fs::Permissions::from_mode(0o700)).unwrap();
        let expected = match case {
            "absolute_xdg" => home.join("xdg/videodock"),
            "override" => home.join("custom-profile"),
            _ => home.join(".local/share/videodock"),
        };
        let helper = Path::new(env!("CARGO_BIN_EXE_videodock-recover"));
        let entry = temp.path().join("videodock");
        if case == "symlink" {
            std::os::unix::fs::symlink(helper, &entry).unwrap();
        }
        let mut command = Command::new(if case == "symlink" { &entry } else { helper });
        if case != "symlink" {
            command.arg("--launch-default");
        }
        command.env("HOME", &home)
            .env_remove("VIDEODOCK_DATA_DIR").env_remove("XDG_DATA_HOME")
            .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        match case {
            "absolute_xdg" => { command.env("XDG_DATA_HOME", home.join("xdg")); }
            "relative_xdg" => { command.env("XDG_DATA_HOME", "relative"); }
            "override" => {
                command.env("XDG_DATA_HOME", home.join("xdg"));
                command.env("VIDEODOCK_DATA_DIR", &expected);
            }
            _ => {}
        }
        let status = command.status().unwrap();
        if expected.join("started").exists() {
            fs::write(expected.join("finish"), b"").unwrap();
            wait_for_file(&expected.join("finished"));
        }
        assert!(status.success(), "default launch failed: {case}");
        assert!(expected.join("started").exists(), "wrong profile: {case}");
    }
}

#[test]
fn update_directory_handoff_child() {
    use std::os::fd::AsRawFd;
    let Some(profile) = std::env::var_os("VIDEODOCK_HANDOFF_TEST_PROFILE") else { return };
    let profile = Path::new(&profile);
    let lease = videodock_core::updater::linux::prepare_update_installation_lease().unwrap().unwrap();
    let flags = unsafe { libc::fcntl(lease.as_raw_fd(), libc::F_GETFD) };
    assert!(flags & libc::FD_CLOEXEC != 0);
    fs::write(profile.join("started"), b"").unwrap();
    wait_for_file(&profile.join("finish"));
    drop(lease);
    fs::write(profile.join("finished"), b"").unwrap();
}

#[test]
fn updated_app_retains_directory_lease_and_disables_exec_inheritance() {
    use std::os::{fd::AsRawFd, unix::process::CommandExt};
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join(".local/lib");
    let installation = parent.join("videodock");
    let profile = temp.path().join("profile");
    fs::create_dir_all(&installation).unwrap();
    fs::create_dir(&profile).unwrap();
    let installed = installation.join("videodock");
    fs::copy(std::env::current_exe().unwrap(), &installed).unwrap();
    let lock = fs::File::open(&parent).unwrap();
    lock.try_lock().unwrap();
    let fd = lock.as_raw_fd();
    let mut command = Command::new(&installed);
    command.args(["--exact", "update_directory_handoff_child"])
        .env("VIDEODOCK_HANDOFF_TEST_PROFILE", &profile)
        .env("VIDEODOCK_UPDATE_STAGE", installation.join(".videodock-update-test"))
        .env("VIDEODOCK_UPDATE_DIRECTORY_FD", fd.to_string())
        .stdout(std::process::Stdio::null());
    unsafe {
        command.pre_exec(move || {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().unwrap();
    drop(lock);
    wait_for_file(&profile.join("started"));
    let competing = fs::File::open(&parent).unwrap();
    let protected = competing.try_lock().is_err();
    fs::write(profile.join("finish"), b"").unwrap();
    let status = child.wait().unwrap();
    competing.try_lock().unwrap();
    assert!(protected);
    assert!(status.success());
}

#[test]
fn directory_handoff_child() {
    let Some(profile) = std::env::var_os("VIDEODOCK_HANDOFF_TEST_PROFILE") else { return };
    let profile = Path::new(&profile);
    let handoff = videodock_core::updater::linux::prepare_launch_handoff().unwrap().unwrap();
    fs::write(profile.join("started"), b"").unwrap();
    wait_for_file(&profile.join("proceed"));
    let profile_lock = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(profile.join("state.lock")).unwrap();
    profile_lock.try_lock().unwrap();
    let _installation = handoff.profile_locked();
    fs::write(profile.join("locked"), b"").unwrap();
    wait_for_file(&profile.join("finish"));
    fs::write(profile.join("finished"), b"").unwrap();
}

#[test]
fn launch_retains_directory_lock_until_application_exits() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join(".local/lib");
    let installation = parent.join("videodock");
    let profile = temp.path().join("profile");
    fs::create_dir_all(&installation).unwrap();
    fs::create_dir(&profile).unwrap();
    let installed = installation.join("videodock");
    let unfinished = parent.join(".videodock-preparing-install.unrelated");
    fs::create_dir(&unfinished).unwrap();
    fs::write(unfinished.join("keep"), b"unrelated data").unwrap();
    let test_binary = std::env::current_exe().unwrap();
    fs::write(&installed, format!("#!/bin/sh\nexec '{}' --exact directory_handoff_child\n",
        test_binary.display())).unwrap();
    fs::set_permissions(&installed, fs::Permissions::from_mode(0o700)).unwrap();
    let mut supervisor = Command::new(env!("CARGO_BIN_EXE_videodock-recover"))
        .arg("--launch").args([&installed, &profile])
        .env("VIDEODOCK_HANDOFF_TEST_PROFILE", &profile)
        .stdout(std::process::Stdio::null()).spawn().unwrap();
    wait_for_file(&profile.join("started"));
    let directory = fs::File::open(&parent).unwrap();
    let held_before_profile = directory.try_lock().is_err();
    fs::write(profile.join("proceed"), b"").unwrap();
    wait_for_file(&profile.join("locked"));
    let status = supervisor.wait().unwrap();
    let held_after_profile = directory.try_lock().is_err();
    fs::write(profile.join("finish"), b"").unwrap();
    wait_for_file(&profile.join("finished"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while directory.try_lock().is_err() {
        assert!(std::time::Instant::now() < deadline, "installation lock was not released");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(held_before_profile);
    assert!(status.success());
    assert!(held_after_profile, "installation became available while application was running");
    assert_eq!(fs::read(unfinished.join("keep")).unwrap(), b"unrelated data");
}

#[test]
fn launch_retains_installer_lock_after_supervisor_is_killed() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join(".local/lib");
    let installation = parent.join("videodock");
    let profile = temp.path().join("profile");
    fs::create_dir_all(&installation).unwrap();
    fs::create_dir(&profile).unwrap();
    let installed = installation.join("videodock");
    fs::write(&installed, br#"#!/usr/bin/python3
import os, time
p = os.environ["VIDEODOCK_DATA_DIR"]
open(os.path.join(p, "started"), "w").close()
while not os.path.exists(os.path.join(p, "finish")): time.sleep(.01)
open(os.path.join(p, "finished"), "w").close()
"#).unwrap();
    fs::set_permissions(&installed, fs::Permissions::from_mode(0o700)).unwrap();
    let mut supervisor = Command::new(env!("CARGO_BIN_EXE_videodock-recover"))
        .arg("--launch").args([&installed, &profile]).spawn().unwrap();
    wait_for_file(&profile.join("started"));
    supervisor.kill().unwrap();
    supervisor.wait().unwrap();
    let lock = fs::File::open(&parent).unwrap();
    let retained = lock.try_lock().is_err();
    fs::write(profile.join("finish"), b"").unwrap();
    wait_for_file(&profile.join("finished"));
    assert!(retained, "child did not retain the installer lock");
}

#[test]
fn launch_keeps_installation_locked_if_supervisor_is_killed() {
    use std::{thread, time::{Duration, Instant}};
    let temp = tempfile::tempdir().unwrap();
    let profile = temp.path().join("profile");
    let installed = temp.path().join("videodock");
    fs::create_dir(&profile).unwrap();
    fs::write(profile.join("state.sqlite"), b"history").unwrap();
    fs::write(&installed, br#"#!/usr/bin/python3
import fcntl, os, socket, time
p = os.environ["VIDEODOCK_DATA_DIR"]
open(os.path.join(p, "started"), "w").close()
while not os.path.exists(os.path.join(p, "proceed")): time.sleep(.01)
lock = open(os.path.join(p, "state.lock"), "w")
fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
try: socket.socket(fileno=int(os.environ["VIDEODOCK_LAUNCH_READY_FD"])).send(b"\x01")
except OSError: pass
os.close(int(os.environ["VIDEODOCK_LAUNCH_LOCK_FD"]))
open(os.path.join(p, "locked"), "w").close()
while not os.path.exists(os.path.join(p, "finish")): time.sleep(.01)
open(os.path.join(p, "finished"), "w").close()
"#).unwrap();
    fs::set_permissions(&installed, fs::Permissions::from_mode(0o700)).unwrap();
    let mut supervisor = Command::new(env!("CARGO_BIN_EXE_videodock-recover"))
        .arg("--launch").args([&installed, &profile]).spawn().unwrap();
    let wait_for = |path: &Path| {
        let until = Instant::now() + Duration::from_secs(10);
        while !path.exists() {
            assert!(Instant::now() < until, "timeout waiting for {}", path.display());
            thread::sleep(Duration::from_millis(10));
        }
    };
    wait_for(&profile.join("started"));
    supervisor.kill().unwrap();
    supervisor.wait().unwrap();
    let installation_lock = fs::OpenOptions::new().read(true).write(true)
        .open(temp.path().join(".videodock-update.lock")).unwrap();
    assert!(installation_lock.try_lock().is_err(), "child must retain installation lock");
    fs::write(profile.join("proceed"), b"").unwrap();
    wait_for(&profile.join("locked"));
    installation_lock.try_lock().unwrap();
    let profile_lock = fs::OpenOptions::new().read(true).write(true)
        .open(profile.join("state.lock")).unwrap();
    assert!(profile_lock.try_lock().is_err());
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    fs::write(profile.join("finish"), b"").unwrap();
    wait_for_file(&profile.join("finished"));
}

#[test]
fn legacy_child_can_lose_installation_lock_when_supervisor_is_killed() {
    let temp = tempfile::tempdir().unwrap();
    let profile = temp.path().join("profile");
    let installed = temp.path().join("videodock");
    fs::create_dir(&profile).unwrap();
    fs::write(profile.join("state.sqlite"), b"history").unwrap();
    fs::write(&installed, br#"#!/usr/bin/python3
import os, time
p = os.environ["VIDEODOCK_DATA_DIR"]
os.close(int(os.environ["VIDEODOCK_LAUNCH_LOCK_FD"]))
os.close(int(os.environ["VIDEODOCK_LAUNCH_READY_FD"]))
open(os.path.join(p, "started"), "w").close()
while not os.path.exists(os.path.join(p, "finish")): time.sleep(.01)
open(os.path.join(p, "finished"), "w").close()
"#).unwrap();
    fs::set_permissions(&installed, fs::Permissions::from_mode(0o700)).unwrap();
    let mut supervisor = Command::new(env!("CARGO_BIN_EXE_videodock-recover"))
        .arg("--launch").args([&installed, &profile]).spawn().unwrap();
    wait_for_file(&profile.join("started"));
    supervisor.kill().unwrap();
    supervisor.wait().unwrap();
    let installation_lock = fs::OpenOptions::new().read(true).write(true)
        .open(temp.path().join(".videodock-update.lock")).unwrap();
    let unlocked = installation_lock.try_lock().is_ok();
    fs::write(profile.join("finish"), b"").unwrap();
    wait_for_file(&profile.join("finished"));
    assert!(unlocked, "legacy child unexpectedly retained the installation lock");
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
}

#[test]
fn launch_confirms_profile_before_releasing_installation() {
    use std::{thread, time::{Duration, Instant}};
    let temp = tempfile::tempdir().unwrap();
    let profile = temp.path().join("profile");
    let installed = temp.path().join("videodock");
    fs::create_dir(&profile).unwrap();
    fs::write(profile.join("state.sqlite"), b"history").unwrap();
    fs::write(&installed, br#"#!/usr/bin/python3
import fcntl, os, socket, time
p = os.environ["VIDEODOCK_DATA_DIR"]
open(os.path.join(p, "started"), "w").close()
while not os.path.exists(os.path.join(p, "proceed")): time.sleep(.01)
lock = open(os.path.join(p, "state.lock"), "w")
fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
socket.socket(fileno=int(os.environ["VIDEODOCK_LAUNCH_READY_FD"])).send(b"\x01")
os.close(int(os.environ["VIDEODOCK_LAUNCH_LOCK_FD"]))
while not os.path.exists(os.path.join(p, "finish")): time.sleep(.01)
open(os.path.join(p, "finished"), "w").close()
"#).unwrap();
    fs::set_permissions(&installed, fs::Permissions::from_mode(0o700)).unwrap();
    let mut supervisor = Command::new(env!("CARGO_BIN_EXE_videodock-recover"))
        .arg("--launch").args([&installed, &profile]).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !profile.join("started").exists() {
        assert!(Instant::now() < deadline, "child did not start");
        thread::sleep(Duration::from_millis(10));
    }
    let installation_lock = fs::OpenOptions::new().read(true).write(true)
        .open(temp.path().join(".videodock-update.lock")).unwrap();
    assert!(installation_lock.try_lock().is_err());
    fs::write(profile.join("proceed"), b"").unwrap();
    loop {
        if let Some(status) = supervisor.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < deadline, "supervisor did not receive confirmation");
        thread::sleep(Duration::from_millis(10));
    }
    while installation_lock.try_lock().is_err() {
        assert!(Instant::now() < deadline, "installation remained locked");
        thread::sleep(Duration::from_millis(10));
    }
    let profile_lock = fs::OpenOptions::new().read(true).write(true)
        .open(profile.join("state.lock")).unwrap();
    assert!(profile_lock.try_lock().is_err());
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    fs::write(profile.join("finish"), b"").unwrap();
    wait_for_file(&profile.join("finished"));
}

#[test]
fn launch_without_confirmation_waits_for_child_exit() {
    use std::{thread, time::{Duration, Instant}};
    let temp = tempfile::tempdir().unwrap();
    let profile = temp.path().join("profile");
    let installed = temp.path().join("videodock");
    fs::create_dir(&profile).unwrap();
    fs::write(&installed, br#"#!/usr/bin/python3
import os, time
p = os.environ["VIDEODOCK_DATA_DIR"]
os.close(int(os.environ["VIDEODOCK_LAUNCH_READY_FD"]))
os.close(int(os.environ["VIDEODOCK_LAUNCH_LOCK_FD"]))
open(os.path.join(p, "started"), "w").close()
while not os.path.exists(os.path.join(p, "finish")): time.sleep(.01)
"#).unwrap();
    fs::set_permissions(&installed, fs::Permissions::from_mode(0o700)).unwrap();
    let mut supervisor = Command::new(env!("CARGO_BIN_EXE_videodock-recover"))
        .arg("--launch").args([&installed, &profile]).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !profile.join("started").exists() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    let installation_lock = fs::OpenOptions::new().read(true).write(true)
        .open(temp.path().join(".videodock-update.lock")).unwrap();
    assert!(installation_lock.try_lock().is_err());
    assert!(supervisor.try_wait().unwrap().is_none());
    fs::write(profile.join("finish"), b"").unwrap();
    assert!(!supervisor.wait().unwrap().success());
    installation_lock.try_lock().unwrap();
}

#[test]
fn launch_restores_pending_transaction_before_starting_old_binary() {
    use std::{thread, time::{Duration, Instant}};
    let temp = tempfile::tempdir().unwrap();
    let (stage, installed, profile) = fixture(temp.path());
    let old = br#"#!/usr/bin/python3
import fcntl, os, socket, time
p = os.environ["VIDEODOCK_DATA_DIR"]
lock = open(os.path.join(p, "state.lock"), "w")
fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
socket.socket(fileno=int(os.environ["VIDEODOCK_LAUNCH_READY_FD"])).send(b"\x01")
os.close(int(os.environ["VIDEODOCK_LAUNCH_LOCK_FD"]))
open(os.path.join(p, "started"), "w").close()
while not os.path.exists(os.path.join(p, "finish")): time.sleep(.01)
open(os.path.join(p, "finished"), "w").close()
"#;
    fs::write(stage.join("previous"), old).unwrap();
    fs::set_permissions(stage.join("previous"), fs::Permissions::from_mode(0o700)).unwrap();
    let journal = stage.join("transaction.json");
    let mut transaction: serde_json::Value = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
    transaction["previous_sha256"] = sha(old).into();
    fs::write(&journal, serde_json::to_vec(&transaction).unwrap()).unwrap();
    let mut supervisor = Command::new(env!("CARGO_BIN_EXE_videodock-recover"))
        .arg("--launch").args([&installed, &profile]).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !profile.join("started").exists() {
        assert!(Instant::now() < deadline, "restored application did not start");
        thread::sleep(Duration::from_millis(10));
    }
    assert!(supervisor.wait().unwrap().success());
    assert_eq!(fs::read(&installed).unwrap(), old);
    assert_eq!(fs::read(stage.join("previous")).unwrap(), old);
    assert_eq!(fs::read(profile.join("state.sqlite")).unwrap(), b"history");
    assert!(stage.join("rolled-back").is_file());
    fs::write(profile.join("finish"), b"").unwrap();
    wait_for_file(&profile.join("finished"));
}

#[test]
fn launch_creates_missing_nested_profile_privately() {
    let temp = tempfile::tempdir().unwrap();
    let profile = temp.path().join("data/videodock");
    let installed = temp.path().join("videodock");
    fs::write(&installed, br#"#!/usr/bin/python3
import fcntl, os, socket, time
p = os.environ["VIDEODOCK_DATA_DIR"]
lock = open(os.path.join(p, "state.lock"), "w")
fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
socket.socket(fileno=int(os.environ["VIDEODOCK_LAUNCH_READY_FD"])).send(b"\x01")
os.close(int(os.environ["VIDEODOCK_LAUNCH_LOCK_FD"]))
open(os.path.join(p, "started"), "w").close()
while not os.path.exists(os.path.join(p, "finish")): time.sleep(.01)
open(os.path.join(p, "finished"), "w").close()
"#).unwrap();
    fs::set_permissions(&installed, fs::Permissions::from_mode(0o700)).unwrap();
    let mut supervisor = Command::new(env!("CARGO_BIN_EXE_videodock-recover"))
        .arg("--launch").args([&installed, &profile]).spawn().unwrap();
    wait_for_file(&profile.join("started"));
    assert!(supervisor.wait().unwrap().success());
    for path in [temp.path().join("data"), profile.clone()] {
        assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o700);
    }
    fs::write(profile.join("finish"), b"").unwrap();
    wait_for_file(&profile.join("finished"));
}

#[test]
fn missing_profile_is_not_created_with_pending_update_or_symlink_parent() {
    let temp = tempfile::tempdir().unwrap();
    let installed = temp.path().join("videodock");
    fs::write(&installed, b"unused").unwrap();
    let profile = temp.path().join("profile");
    let stage = temp.path().join(".videodock-update-pending");
    fs::create_dir(&stage).unwrap();
    let recovery = env!("CARGO_BIN_EXE_videodock-recover");
    assert!(!Command::new(recovery).arg("--launch").args([&installed, &profile]).status().unwrap().success());
    assert!(!profile.exists());

    let other = tempfile::tempdir().unwrap();
    let installed = other.path().join("videodock");
    fs::write(&installed, b"unused").unwrap();
    let target = other.path().join("target");
    fs::create_dir(&target).unwrap();
    let link = other.path().join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(!Command::new(recovery).arg("--launch").args([&installed, &link.join("profile")]).status().unwrap().success());
    assert!(!target.join("profile").exists());
}
