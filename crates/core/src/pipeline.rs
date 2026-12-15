use crate::{
    adaptive,
    transfer::{self, Limiter, Progress},
};
use anyhow::{Context, Result, bail, ensure};
use reqwest::Client;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::Command,
};
use tokio_util::sync::CancellationToken;
use videodock_media::{Media, Protocol, Selection, choose_formats};
mod tiktok;

#[derive(Clone)]
pub struct Options {
    pub selection: Selection,
    pub output_dir: PathBuf,
    pub filename: Option<String>,
    pub embed_subtitles: bool,
    pub tags: bool,
    pub skip_duplicates: bool,
}

#[derive(Clone, Debug)]
pub struct PipelineProgress {
    pub phase: String,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub speed: f64,
    pub percent: f64,
}

#[derive(Clone, Debug)]
pub struct Output {
    pub path: PathBuf,
    pub files: Vec<PathBuf>,
    pub size: u64,
    pub info: Value,
}

pub async fn prepare(client: &Client, media: &mut Media, cancel: &CancellationToken) -> Result<()> {
    let mut formats = Vec::new();
    let mut errors = Vec::new();
    ensure!(
        media.formats.len() <= 2048,
        "Слишком много форматов в ответе сервиса"
    );
    for format in media.formats.drain(..) {
        let mut format = format;
        format.cookies.extend(media.cookies.clone());
        let mut candidate = Media {
            kind: media.kind.clone(),
            formats: vec![format.clone()],
            ..Default::default()
        };
        let result = match format.protocol {
            Protocol::Http | Protocol::Sabr => Ok(()),
            Protocol::Hls => adaptive::expand(client, &mut candidate, cancel).await,
            Protocol::Dash => crate::dash::expand(client, &mut candidate, cancel).await,
        };
        match result {
            Ok(()) => formats.extend(candidate.formats),
            Err(error) => errors.push(error),
        }
    }
    if formats.is_empty() && !errors.is_empty() {
        return Err(errors.remove(0));
    }
    media.formats = formats;
    Ok(())
}

pub fn safe_name(value: &str) -> String {
    let mut result = String::new();
    for ch in value.chars() {
        let ch = if ch.is_control() || "<>:\"/\\|?*".contains(ch) {
            '_'
        } else {
            ch
        };
        if result.len() + ch.len_utf8() > 180 {
            break;
        }
        result.push(ch);
    }
    let name = result.trim().trim_matches('.').trim();
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|v| matches!(v, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"));
    if name.is_empty() {
        "media".into()
    } else if reserved {
        format!("_{name}")
    } else {
        name.into()
    }
}

pub async fn probe(path: &Path) -> Result<Value> {
    let result=Command::new(crate::platform::media_tool("ffprobe")).args(["-v","error","-protocol_whitelist","file,pipe,crypto,data","-show_entries","format=duration,size,bit_rate:stream=codec_type,codec_name,width,height,bit_rate,sample_rate,channels,avg_frame_rate,bits_per_raw_sample","-of","json"])
        .arg(path).kill_on_drop(true).output().await.context("FFprobe не установлен")?;
    ensure!(
        result.status.success(),
        "FFprobe не смог прочитать готовый медиафайл"
    );
    ensure!(
        result.stdout.len() <= 8 * 1024 * 1024,
        "Слишком большой отчёт FFprobe"
    );
    Ok(serde_json::from_slice(&result.stdout)?)
}

async fn ffmpeg(
    args: Vec<String>,
    duration: Option<f64>,
    cancel: &CancellationToken,
    progress: Arc<dyn Fn(PipelineProgress) + Send + Sync>,
) -> Result<()> {
    let mut child = Command::new(crate::platform::media_tool("ffmpeg"))
        .args([
            "-hide_banner",
            "-nostdin",
            "-y",
            "-v",
            "error",
            "-progress",
            "pipe:1",
        ])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("FFmpeg не установлен")?;
    let stdout = child.stdout.take().context("Нет канала FFmpeg")?;
    let mut lines = BufReader::new(stdout).lines();
    let mut stderr = child.stderr.take().context("Нет error канала FFmpeg")?;
    let error_task = tokio::spawn(async move {
        let mut tail = Vec::new();
        let mut chunk = [0; 4096];
        while let Ok(n) = stderr.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            tail.extend_from_slice(&chunk[..n]);
            if tail.len() > 8192 {
                tail.drain(..tail.len() - 8192);
            }
        }
        tail
    });
    loop {
        let line = tokio::select! {_ = cancel.cancelled()=>{child.kill().await.ok();child.wait().await.ok();error_task.abort();bail!("Обработка приостановлена")},line=lines.next_line()=>line?};
        let Some(line) = line else { break };
        if let Some(seconds) = line
            .strip_prefix("out_time_us=")
            .and_then(|s| s.parse::<f64>().ok())
            .map(|n| n / 1_000_000.0)
        {
            progress(PipelineProgress {
                phase: "processing".into(),
                downloaded: 0,
                total: None,
                speed: 0.0,
                percent: duration
                    .filter(|d| *d > 0.0)
                    .map(|d| 90.0 + 9.0 * (seconds / d).clamp(0.0, 1.0))
                    .unwrap_or(95.0),
            });
        }
    }
    let status = tokio::select! {_ = cancel.cancelled()=>{child.kill().await.ok();child.wait().await.ok();bail!("Обработка приостановлена")},status=child.wait()=>status?};
    let errors = error_task.await.unwrap_or_default();
    if !status.success() {
        let error = String::from_utf8_lossy(&errors);
        bail!(
            "FFmpeg не завершил обработку: {}",
            error.chars().take(1500).collect::<String>()
        )
    }
    Ok(())
}

pub(crate) async fn publish(source: &Path, destination: &Path) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let temp = tempfile::NamedTempFile::new_in(
        destination
            .parent()
            .context("Не указан каталог назначения")?,
    )?;
    let input = tokio::fs::File::open(source).await?;
    let mut output = tokio::fs::File::from_std(temp.reopen()?);
    transfer::copy_file(input, &mut output).await?;
    output.flush().await?;
    output.sync_all().await?;
    drop(output);
    match temp.persist_noclobber(destination) {
        Ok(_) => Ok(()),
        Err(error) => {
            let tempfile::PersistError { error, file: temp } = error;
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                return Err(error.into());
            }
            let output = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(destination)?;
            struct OwnedOutput {
                path: PathBuf,
                committed: bool,
            }
            impl Drop for OwnedOutput {
                fn drop(&mut self) {
                    if !self.committed {
                        std::fs::remove_file(&self.path).ok();
                    }
                }
            }
            let mut guard = OwnedOutput {
                path: destination.to_path_buf(),
                committed: false,
            };
            let input = tokio::fs::File::from_std(temp.reopen()?);
            let mut output = tokio::fs::File::from_std(output);
            transfer::copy_file(input, &mut output).await?;
            output.flush().await?;
            output.sync_all().await?;
            guard.committed = true;
            Ok(())
        }
    }
}

fn unique_path(folder: &Path, stem: &str, ext: &str) -> PathBuf {
    let mut path = folder.join(format!("{stem}.{ext}"));
    let mut number = 1;
    while path.symlink_metadata().is_ok() {
        path = folder.join(format!("{stem} ({number}).{ext}"));
        number += 1;
    }
    path
}

fn output_stem(media: &Media, filename: Option<&str>) -> String {
    let stem = filename
        .map(|filename| {
            Path::new(filename)
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_else(|| media.title.clone());
    safe_name(&stem)
}

/// Reads occupied names without reserving a path or creating files.
pub fn preview_output_path(
    media: &Media,
    output_dir: &Path,
    filename: Option<&str>,
    container: &str,
) -> Result<PathBuf> {
    ensure!(
        output_dir.is_absolute(),
        "Нужен абсолютный путь к папке загрузок"
    );
    let ext = container.to_ascii_lowercase();
    ensure!(
        ["mp4", "mkv", "webm", "mp3", "m4a", "ogg", "flac", "wav"].contains(&ext.as_str()),
        "Неизвестный контейнер"
    );
    let destination = unique_path(output_dir, &output_stem(media, filename), &ext);
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        ensure!(
            destination.as_os_str().encode_wide().count() < 245,
            "Слишком длинный путь. Выбери более короткую папку"
        );
    }
    Ok(destination)
}

struct PublishedFiles(Vec<PathBuf>);
impl Drop for PublishedFiles {
    fn drop(&mut self) {
        for path in &self.0 {
            std::fs::remove_file(path).ok();
        }
    }
}

async fn publish_outputs(
    assembled: &Path,
    media: &Media,
    options: &Options,
    subtitles: Vec<(String, String, PathBuf, &'static str)>,
    cancel: &CancellationToken,
) -> Result<(Vec<PathBuf>, u64)> {
    let ext = options.selection.container.to_ascii_lowercase();
    let mut destination = preview_output_path(
        media,
        &options.output_dir,
        options.filename.as_deref(),
        &ext,
    )?;
    let mut published = PublishedFiles(Vec::new());
    loop {
        ensure!(!cancel.is_cancelled(), "Загрузка приостановлена");
        match publish(assembled, &destination).await {
            Ok(()) => break,
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists) =>
            {
                destination = preview_output_path(
                    media,
                    &options.output_dir,
                    options.filename.as_deref(),
                    &ext,
                )?;
            }
            Err(error) => return Err(error),
        }
    }
    published.0.push(destination.clone());
    let stem = destination
        .file_stem()
        .context("Не указано имя медиафайла")?
        .to_string_lossy();
    if !options.embed_subtitles {
        for (_, id, path, suffix) in subtitles {
            ensure!(!cancel.is_cancelled(), "Загрузка приостановлена");
            let sidecar = unique_path(
                &options.output_dir,
                &format!("{stem}.{}", safe_name(&id)),
                suffix,
            );
            publish(&path, &sidecar).await?;
            published.0.push(sidecar);
        }
    }
    let size = tokio::fs::metadata(&destination).await?.len();
    Ok((std::mem::take(&mut published.0), size))
}

async fn prepare_http_partial(path: &Path, identity: &str) -> Result<()> {
    let identity_path = path.with_extension("identity");
    match tokio::fs::File::open(&identity_path).await {
        Ok(file) => {
            let mut saved = Vec::new();
            file.take(65).read_to_end(&mut saved).await?;
            if saved == identity.as_bytes() {
                return Ok(());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("Не удалось проверить частичную загрузку"),
    }
    for stale in [path.to_path_buf(), path.with_extension("http.json")] {
        match tokio::fs::remove_file(stale).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).context("Не удалось очистить старую частичную загрузку");
            }
        }
    }
    tokio::fs::write(identity_path, identity).await?;
    Ok(())
}

pub async fn run(
    mut media: Media,
    client: Client,
    options: Options,
    staging_dir: PathBuf,
    cancel: CancellationToken,
    limiter: Arc<Limiter>,
    on_progress: Arc<dyn Fn(PipelineProgress) + Send + Sync>,
) -> Result<Output> {
    let ext = options.selection.container.to_ascii_lowercase();
    preview_output_path(
        &media,
        &options.output_dir,
        options.filename.as_deref(),
        &ext,
    )?;
    tokio::fs::create_dir_all(&staging_dir).await?;
    tokio::fs::create_dir_all(&options.output_dir).await?;
    prepare(&client, &mut media, &cancel).await?;
    let selected = choose_formats(&media.formats, &options.selection)?;
    ensure!(
        options.selection.media_type != "audio"
            || selected.len() <= 1
            || !matches!(ext.as_str(), "mp3" | "wav" | "flac"),
        "Контейнер {ext} поддерживает только одну аудиодорожку; выберите M4A, MP4, MKV, OGG или WebM"
    );
    let total = selected.iter().try_fold(0u64, |sum, format| {
        format.size.and_then(|size| sum.checked_add(size))
    });
    let states = Arc::new(std::sync::Mutex::new(vec![
        Progress {
            downloaded: 0,
            total: None,
            speed: 0.0,
        };
        selected.len()
    ]));
    let permits = Arc::new(tokio::sync::Semaphore::new(4));
    let sabr_audio = selected
        .iter()
        .filter(|format| format.has_audio())
        .find_map(|format| format.sabr.clone().zip(format.size));
    let mut transfers = tokio::task::JoinSet::new();
    for (index, format) in selected.iter().cloned().enumerate() {
        // Index-based provider IDs can point to another rendition after metadata refresh.
        let identity = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&serde_json::json!({
                "source": [&media.id, &media.url], "id": &format.id, "ext": &format.ext,
                "width": format.width, "height": format.height, "fps": format.fps,
                "video_codec": &format.video_codec, "audio_codec": &format.audio_codec,
                "audio_track": &format.audio_track_id, "audio_language": &format.audio_language,
                "size": format.size, "bitrate": format.bitrate,
            }))?)
        );
        let sabr_audio = sabr_audio.clone();
        let (client, staging_dir, cancel, limiter) = (
            client.clone(),
            staging_dir.clone(),
            cancel.clone(),
            limiter.clone(),
        );
        let (states, on_progress, permits) = (states.clone(), on_progress.clone(), permits.clone());
        transfers.spawn(async move {
            let _permit = tokio::select! {
                _ = cancel.cancelled() => bail!("Загрузка приостановлена"),
                permit = permits.acquire_owned() => permit?,
            };
            let partial =
                staging_dir.join(format!("stream-{index}-{}.part", safe_name(&format.id)));
            let callback = Arc::new(move |p: Progress| {
                let mut states = states
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                states[index] = Progress {
                    downloaded: states[index].downloaded.max(p.downloaded),
                    ..p
                };
                let downloaded = states.iter().map(|state| state.downloaded).sum();
                let percent = total
                    .filter(|n| *n > 0)
                    .map(|n| 80.0 * downloaded as f64 / n as f64)
                    .unwrap_or_else(|| {
                        80.0 * states
                            .iter()
                            .map(|state| {
                                state
                                    .total
                                    .filter(|n| *n > 0)
                                    .map(|n| state.downloaded as f64 / n as f64)
                                    .unwrap_or(0.0)
                            })
                            .sum::<f64>()
                            / states.len() as f64
                    });
                on_progress(PipelineProgress {
                    phase: "downloading".into(),
                    downloaded,
                    total,
                    speed: states.iter().map(|state| state.speed).sum(),
                    percent: percent.clamp(0.0, 80.0),
                });
            }) as Arc<dyn Fn(Progress) + Send + Sync>;
            let path = match format.protocol {
                Protocol::Sabr => {
                    crate::sabr::download(
                        format
                            .sabr
                            .as_ref()
                            .context("Нет временных данных SABR; обновите ссылку")?,
                        sabr_audio
                            .as_ref()
                            .map(|(delivery, bytes)| (delivery, *bytes)),
                        format.size.context("YouTube не указал размер SABR")?,
                        &staging_dir.join(format!("sabr-{index}")),
                        &cancel,
                        &limiter,
                        callback.clone(),
                    )
                    .await?
                }
                Protocol::Http => {
                    prepare_http_partial(&partial, &identity).await?;
                    transfer::download_with_cookies(
                        &client,
                        &format.url,
                        &format.headers,
                        &format.cookies,
                        &partial,
                        &cancel,
                        &limiter,
                        callback.clone(),
                    )
                    .await?;
                    partial
                }
                Protocol::Hls => {
                    adaptive::download_hls(
                        &client,
                        &format,
                        &staging_dir.join(format!("hls-{index}-{identity}")),
                        &cancel,
                        &limiter,
                        callback.clone(),
                    )
                    .await?
                }
                Protocol::Dash => {
                    crate::dash::download_dash(
                        &client,
                        &format,
                        &staging_dir.join(format!("dash-{index}")),
                        &cancel,
                        &limiter,
                        callback.clone(),
                    )
                    .await?
                }
            };
            let size = tokio::fs::metadata(&path).await?.len();
            callback(Progress {
                downloaded: size,
                total: Some(size),
                speed: 0.0,
            });
            Ok::<_, anyhow::Error>((index, path))
        });
    }
    let mut inputs = vec![PathBuf::new(); selected.len()];
    while let Some(result) = transfers.join_next().await {
        let (index, path) = result??;
        inputs[index] = path;
    }
    let downloaded = states
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .map(|state| state.downloaded)
        .sum::<u64>();
    let mut subtitles = Vec::new();
    for requested in &options.selection.subtitles {
        let (track, id) = crate::subtitles::select(&media.subtitles, requested)?;
        let raw = staging_dir.join(format!("subtitle-{}.raw", safe_name(&id)));
        transfer::download_with_cookies(
            &client,
            &track.url,
            &BTreeMap::new(),
            &media.cookies,
            &raw,
            &cancel,
            &limiter,
            Arc::new(|_| {}),
        )
        .await?;
        ensure!(
            tokio::fs::metadata(&raw).await?.len() <= 16 * 1024 * 1024,
            "Слишком большой файл субтитров"
        );
        let (data, suffix) = crate::subtitles::normalize(&tokio::fs::read(raw).await?, &track.ext)?;
        let path = staging_dir.join(format!("subtitle-{}.{}", safe_name(&id), suffix));
        tokio::fs::write(&path, data).await?;
        subtitles.push((track.language, id, path, suffix));
    }
    let mut args = Vec::new();
    for path in &inputs {
        args.extend([
            "-protocol_whitelist".into(),
            "file,pipe,crypto,data".into(),
            "-i".into(),
            path.to_string_lossy().into_owned(),
        ]);
    }
    if options.embed_subtitles {
        for (_, _, path, _) in &subtitles {
            args.extend([
                "-protocol_whitelist".into(),
                "file,pipe,crypto,data".into(),
                "-i".into(),
                path.to_string_lossy().into_owned(),
            ]);
        }
    }
    if options.selection.media_type == "audio" {
        for index in 0..inputs.len() {
            args.extend(["-map".into(), format!("{index}:a:0")]);
        }
        args.push("-vn".into());
        let mut compatible = true;
        for (index, format) in selected.iter().enumerate() {
            let mut source_codec = format
                .audio_codec
                .clone()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if options.selection.audio_bitrate == 0
                && (source_codec.is_empty() || source_codec == "unknown")
                && let Ok(info) = probe(&inputs[index]).await
            {
                source_codec = info["streams"]
                    .as_array()
                    .and_then(|streams| streams.iter().find(|s| s["codec_type"] == "audio"))
                    .and_then(|s| s["codec_name"].as_str())
                    .unwrap_or("")
                    .to_owned();
            }
            compatible &= match ext.as_str() {
                "mp3" => source_codec == "mp3",
                "m4a" | "mp4" => {
                    source_codec.starts_with("aac")
                        || source_codec.starts_with("mp4a")
                        || ["alac", "ac3", "eac3"].contains(&source_codec.as_str())
                }
                "ogg" => ["opus", "vorbis", "flac"].contains(&source_codec.as_str()),
                "flac" => source_codec == "flac",
                "wav" => source_codec.starts_with("pcm_"),
                "webm" => ["opus", "vorbis"].contains(&source_codec.as_str()),
                "mkv" => true,
                _ => false,
            };
        }
        let codec = if options.selection.audio_bitrate == 0 && compatible {
            "copy"
        } else {
            match ext.as_str() {
                "mp3" => "libmp3lame",
                "m4a" | "mp4" => "aac",
                "ogg" => "libvorbis",
                "webm" => "libopus",
                "flac" => "flac",
                "wav" => "pcm_s24le",
                _ => "copy",
            }
        };
        args.extend(["-c:a".into(), codec.into()]);
        if codec != "copy" && matches!(ext.as_str(), "mp3" | "m4a" | "mp4" | "ogg" | "webm") {
            let bitrate = options.selection.audio_bitrate;
            if bitrate > 0 {
                ensure!((32..=1536).contains(&bitrate), "Неверный битрейт аудио");
                ensure!(
                    ext != "mp3" || bitrate <= 320,
                    "MP3 поддерживает битрейт до320kbps"
                );
                ensure!(
                    ext != "webm" || bitrate <= 512,
                    "Opus поддерживает битрейт до512kbps"
                );
                args.extend(["-b:a".into(), format!("{bitrate}k")]);
            } else if codec == "libmp3lame" {
                args.extend(["-q:a".into(), "0".into()]);
            } else if codec == "libvorbis" {
                args.extend(["-q:a".into(), "10".into()]);
            } else if codec == "libopus" {
                for (index, input) in inputs.iter().enumerate() {
                    let info = probe(input).await?;
                    let channels = info["streams"]
                        .as_array()
                        .and_then(|streams| {
                            streams
                                .iter()
                                .find(|stream| stream["codec_type"] == "audio")
                        })
                        .and_then(|stream| stream["channels"].as_u64())
                        .filter(|channels| *channels > 0)
                        .context("Не удалось определить каналы выбранной аудиодорожки")?;
                    args.extend([
                        format!("-b:a:{index}"),
                        format!("{}k", channels.saturating_mul(256).min(320)),
                    ]);
                }
            } else {
                args.extend(["-b:a".into(), "320k".into()]);
            }
        }
    } else {
        args.extend(["-map".into(), "0:v:0".into()]);
        if inputs.len() == 1 {
            args.extend(["-map".into(), "0:a?".into()]);
        } else {
            if selected[0].has_audio() {
                args.extend(["-map".into(), "0:a:0".into()]);
            }
            for index in 1..inputs.len() {
                args.extend(["-map".into(), format!("{index}:a:0")]);
            }
        }
        let mut video_codec = "copy";
        let mut audio_codec = "copy";
        if ext == "mp4" && selected.iter().any(|format| matches!(format.ext.as_str(), "webm" | "ogv")) {
            for (index, input) in inputs.iter().enumerate() {
                let info = probe(input).await?;
                for stream in info["streams"].as_array().into_iter().flatten() {
                    match (
                        index,
                        stream["codec_type"].as_str(),
                        stream["codec_name"].as_str(),
                    ) {
                        (0, Some("video"), Some("vp8" | "theora")) => video_codec = "libx264",
                        (_, Some("audio"), Some("vorbis")) => audio_codec = "aac",
                        _ => {}
                    }
                }
            }
        }
        args.extend([
            "-c:v".into(),
            video_codec.into(),
            "-c:a".into(),
            audio_codec.into(),
        ]);
    }
    if options.embed_subtitles {
        for (index, (language, id, _, _)) in subtitles.iter().enumerate() {
            args.extend([
                "-map".into(),
                format!("{}:s:0", inputs.len() + index),
                format!("-metadata:s:s:{index}"),
                format!("language={}", crate::subtitles::language_tag(language)),
                format!("-metadata:s:s:{index}"),
                format!("title={id}"),
            ]);
        }
        args.extend([
            "-c:s".into(),
            if ext == "mp4" || ext == "m4a" {
                "mov_text"
            } else if ext == "webm" {
                "webvtt"
            } else {
                "srt"
            }
            .into(),
        ]);
    }
    if options.tags {
        args.extend([
            "-metadata".into(),
            format!("title={}", media.title),
            "-metadata".into(),
            format!("artist={}", media.channel_title),
        ]);
    } else {
        args.extend(["-map_metadata".into(), "-1".into()]);
    }
    if let Some(credit) = &media.attribution {
        args.extend(["-metadata".into(), format!("comment={credit}")]);
    }
    for (index, format) in selected
        .iter()
        .filter(|format| format.has_audio())
        .enumerate()
    {
        if let Some(language) = &format.audio_language {
            args.extend([
                format!("-metadata:s:a:{index}"),
                format!("language={}", crate::subtitles::language_tag(language)),
            ]);
        }
    }
    if ext == "mp4" || ext == "m4a" {
        args.extend(["-movflags".into(), "+faststart".into()]);
    }
    let assembled = staging_dir.join(format!("result.{ext}"));
    args.push(assembled.to_string_lossy().into_owned());
    on_progress(PipelineProgress {
        phase: "processing".into(),
        downloaded,
        total,
        speed: 0.0,
        percent: 90.0,
    });
    ffmpeg(args, media.duration, &cancel, on_progress.clone()).await?;
    let mut result = probe(&assembled).await?;
    if let Some(expected) = media
        .duration
        .filter(|duration| duration.is_finite() && *duration > 0.0)
    {
        let actual = result["format"]["duration"]
            .as_str()
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|duration| duration.is_finite() && *duration > 0.0)
            .context("Не удалось подтвердить длительность готового файла")?;
        ensure!(
            actual + (expected * 0.02).max(2.0) >= expected,
            "Получен неполный медиафайл: длительность {actual:.1} с вместо {expected:.1} с"
        );
    }
    let streams = result["streams"]
        .as_array()
        .context("В готовом файле нет медиапотоков")?;
    ensure!(
        streams
            .iter()
            .any(|s| s["codec_type"] == options.selection.media_type),
        "Готовый файл не содержит выбранный тип медиа"
    );
    let expected_audio = if options.selection.media_type == "audio" {
        selected.len()
    } else {
        usize::from(selected[0].has_audio()) + selected.len() - 1
    };
    ensure!(
        streams
            .iter()
            .filter(|stream| stream["codec_type"] == "audio")
            .count()
            >= expected_audio,
        "Готовый файл потерял выбранную аудиодорожку"
    );
    ensure!(!cancel.is_cancelled(), "Загрузка приостановлена");
    let mut assembled = assembled;
    if options.selection.media_type == "video"
        && url::Url::parse(&media.url).ok().and_then(|url| url.host_str().map(str::to_owned))
            .is_some_and(|host| host == "tiktok.com" || host.ends_with(".tiktok.com"))
        && let Some(duration) = result["format"]["duration"].as_str().and_then(|s| s.parse::<f64>().ok())
        && let Some(end) = tiktok::cutoff(&assembled, duration, &cancel).await?
    {
        let trimmed = staging_dir.join(format!("content.{ext}"));
        let mut args = vec!["-protocol_whitelist".into(), "file,pipe,crypto,data".into(),
            "-i".into(), assembled.to_string_lossy().into_owned(), "-map".into(), "0".into(),
            "-c".into(), "copy".into(), "-t".into(), format!("{end:.6}")];
        if tiktok::can_copy_prefix(&assembled, end, &cancel).await? {
            args.extend(["-bsf:v:0".into(), format!("noise=drop=gte(pts*tb\\,{:.7})", end - 0.000001)]);
        } else {
            let codec = streams.iter().find(|s| s["codec_type"] == "video")
                .and_then(|s| s["codec_name"].as_str()).context("Неизвестный видеокодек")?;
            args.extend(["-c:v:0".into(), codec.into(), "-fps_mode:v:0".into(), "passthrough".into(),
                "-filter:v:0".into(), format!("select=lt(t\\,{:.7})", end - 0.000001)]);
        }
        if ext == "mp4" { args.extend(["-movflags".into(), "+faststart".into()]); }
        args.push(trimmed.to_string_lossy().into_owned());
        ffmpeg(args, Some(end), &cancel, on_progress.clone()).await?;
        let mut checked = probe(&trimmed).await?;
        let actual = checked["format"]["duration"].as_str().and_then(|s| s.parse::<f64>().ok());
        ensure!(actual.is_some_and(|v| (v-end).abs() < 0.15) && checked["streams"].as_array()
            .is_some_and(|after| after.len() == streams.len() && after.iter().zip(streams)
                .all(|(a,b)| a["codec_type"] == b["codec_type"] && a["codec_name"] == b["codec_name"])),
            "Не удалось подтвердить длительность и дорожки после удаления заставки TikTok");
        checked["tiktok_outro_seconds"] = serde_json::json!(duration - end);
        assembled = trimmed;
        result = checked;
    }
    let (files, size) = publish_outputs(&assembled, &media, &options, subtitles, &cancel).await?;
    let destination = files[0].clone();
    on_progress(PipelineProgress {
        phase: "complete".into(),
        downloaded,
        total: Some(downloaded),
        speed: 0.0,
        percent: 100.0,
    });
    Ok(Output {
        path: destination,
        files,
        size,
        info: result,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn matching_partial_identity_preserves_resume_and_other_files() {
        let temp = tempfile::tempdir().unwrap();
        let partial = temp.path().join("stream.part");
        let metadata = partial.with_extension("http.json");
        let finished = temp.path().join("finished.mp4");
        tokio::fs::write(&finished, b"keep completed output")
            .await
            .unwrap();
        prepare_http_partial(&partial, "first-rendition")
            .await
            .unwrap();
        tokio::fs::write(&partial, b"resume these bytes")
            .await
            .unwrap();
        tokio::fs::write(&metadata, b"keep validator")
            .await
            .unwrap();
        prepare_http_partial(&partial, "first-rendition")
            .await
            .unwrap();
        assert_eq!(
            tokio::fs::read(&partial).await.unwrap(),
            b"resume these bytes"
        );
        assert_eq!(tokio::fs::read(&metadata).await.unwrap(), b"keep validator");
        prepare_http_partial(&partial, "another-rendition")
            .await
            .unwrap();
        assert!(!partial.exists());
        assert!(!metadata.exists());
        assert_eq!(
            tokio::fs::read(&finished).await.unwrap(),
            b"keep completed output"
        );
        let blocked = temp.path().join("blocked.part");
        tokio::fs::write(&blocked, b"preserve on identity read failure")
            .await
            .unwrap();
        tokio::fs::create_dir(blocked.with_extension("identity"))
            .await
            .unwrap();
        assert!(
            prepare_http_partial(&blocked, "first-rendition")
                .await
                .is_err()
        );
        assert_eq!(
            tokio::fs::read(&blocked).await.unwrap(),
            b"preserve on identity read failure"
        );
    }
    #[cfg(windows)]
    #[test]
    fn windows_preview_measures_utf16_units_instead_of_encoded_bytes() {
        let media = Media {
            title: "Ж".repeat(60),
            ..Default::default()
        };
        let folder = PathBuf::from("C:\\").join("Ж".repeat(70));
        assert!(preview_output_path(&media, &folder, None, "mp4").is_ok());
        let too_long = PathBuf::from("C:\\").join("Ж".repeat(200));
        assert!(preview_output_path(&media, &too_long, None, "mp4").is_err());
    }

    fn output_options(folder: &Path) -> Options {
        Options {
            selection: Selection::default(),
            output_dir: folder.into(),
            filename: None,
            embed_subtitles: false,
            tags: false,
            skip_duplicates: false,
        }
    }

    #[tokio::test]
    async fn external_subtitles_follow_the_actual_unique_media_name() {
        let folder = tempfile::tempdir().unwrap();
        let assembled = folder.path().join("assembled");
        let subtitle = folder.path().join("subtitle");
        let occupied = folder.path().join("clip.mp4");
        let occupied_subtitle = folder.path().join("clip.en.vtt");
        std::fs::write(&assembled, b"complete media").unwrap();
        std::fs::write(&subtitle, b"WEBVTT").unwrap();
        std::fs::write(&occupied, b"previous media").unwrap();
        std::fs::write(&occupied_subtitle, b"previous subtitles").unwrap();
        let media = Media {
            title: "clip".into(),
            ..Default::default()
        };
        let (files, size) = publish_outputs(
            &assembled,
            &media,
            &output_options(folder.path()),
            vec![("en".into(), "en".into(), subtitle, "vtt")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            files,
            [
                folder.path().join("clip (1).mp4"),
                folder.path().join("clip (1).en.vtt")
            ]
        );
        assert_eq!(size, 14);
        assert_eq!(std::fs::read(occupied).unwrap(), b"previous media");
        assert_eq!(
            std::fs::read(occupied_subtitle).unwrap(),
            b"previous subtitles"
        );
        assert!(files.iter().all(|path| path.is_file()));
    }

    #[tokio::test]
    async fn failed_sidecar_publication_removes_only_this_attempts_outputs() {
        let folder = tempfile::tempdir().unwrap();
        let assembled = folder.path().join("assembled");
        let subtitle = folder.path().join("subtitle");
        let occupied = folder.path().join("clip.mp4");
        std::fs::write(&assembled, b"complete media").unwrap();
        std::fs::write(&subtitle, b"WEBVTT").unwrap();
        std::fs::write(&occupied, b"previous media").unwrap();
        let media = Media {
            title: "clip".into(),
            ..Default::default()
        };
        let result = publish_outputs(
            &assembled,
            &media,
            &output_options(folder.path()),
            vec![
                ("en".into(), "en".into(), subtitle.clone(), "vtt"),
                (
                    "ru".into(),
                    "ru".into(),
                    folder.path().join("missing-subtitle"),
                    "vtt",
                ),
            ],
            &CancellationToken::new(),
        )
        .await;
        assert!(result.is_err());
        assert!(!folder.path().join("clip (1).mp4").exists());
        assert!(!folder.path().join("clip (1).en.vtt").exists());
        assert_eq!(std::fs::read(occupied).unwrap(), b"previous media");
        assert_eq!(std::fs::read(assembled).unwrap(), b"complete media");
        assert_eq!(std::fs::read(subtitle).unwrap(), b"WEBVTT");
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn dangling_symlink_is_an_occupied_output_name() {
        let folder = tempfile::tempdir().unwrap();
        let occupied = folder.path().join("clip.mp4");
        std::os::unix::fs::symlink("missing-target", &occupied).unwrap();
        assert_eq!(
            unique_path(folder.path(), "clip", "mp4"),
            folder.path().join("clip (1).mp4")
        );
        assert!(occupied.is_symlink());
    }
    #[test]
    fn path_names_never_escape_or_use_windows_devices() {
        for name in ["../evil", "NUL", "CON.txt", "a/b\\c", ""] {
            let result = safe_name(name);
            assert!(!result.contains(['/', '\\']));
            assert!(!["NUL", "CON.txt"].contains(&result.as_str()));
            assert!(!result.is_empty());
        }
    }
    #[tokio::test]
    async fn publishing_preserves_the_last_partial_buffer() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("staging");
        let target = folder.path().join("result");
        let bytes: Vec<u8> = (0..(2 * 1024 * 1024 + 37)).map(|n| (n % 251) as u8).collect();
        tokio::fs::write(&source, &bytes).await.unwrap();
        publish(&source, &target).await.unwrap();
        assert_eq!(tokio::fs::read(target).await.unwrap(), bytes);
    }

    #[tokio::test]
    async fn concurrent_publish_never_replaces_another_complete_file() {
        let folder = tempfile::tempdir().unwrap();
        let a = folder.path().join("a");
        let b = folder.path().join("b");
        let output = folder.path().join("output");
        tokio::fs::write(&a, b"first complete media").await.unwrap();
        tokio::fs::write(&b, b"second complete media")
            .await
            .unwrap();
        let (left, right) = tokio::join!(publish(&a, &output), publish(&b, &output));
        assert_ne!(left.is_ok(), right.is_ok());
        let bytes = tokio::fs::read(output).await.unwrap();
        assert!(bytes == b"first complete media" || bytes == b"second complete media");
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 3);
    }
}
