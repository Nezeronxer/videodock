use anyhow::{Context, Result, ensure};
use reqwest::{
    Client, Response, StatusCode,
    header::{CONTENT_LENGTH, CONTENT_RANGE, ETAG},
};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    fs::OpenOptions,
    io::{AsyncWriteExt, BufWriter},
    sync::Mutex,
    time::sleep,
};
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
pub(crate) struct MediaForbidden;

impl std::fmt::Display for MediaForbidden {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Медиасервер вернул HTTP 403")
    }
}

impl std::error::Error for MediaForbidden {}

#[derive(Clone, Copy, Debug)]
pub struct Progress {
    pub downloaded: u64,
    pub total: Option<u64>,
    pub speed: f64,
}

pub struct Limiter {
    limit: AtomicU64,
    next: Mutex<Instant>,
}
impl Limiter {
    pub fn new(bytes_per_second: u64) -> Self {
        Self {
            limit: AtomicU64::new(bytes_per_second),
            next: Mutex::new(Instant::now()),
        }
    }
    pub fn set(&self, bytes_per_second: u64) {
        self.limit.store(bytes_per_second, Ordering::Relaxed);
    }
    pub(crate) async fn wait(&self, bytes: u64, cancel: &CancellationToken) -> Result<()> {
        let limit = self.limit.load(Ordering::Relaxed);
        if limit == 0 {
            return Ok(());
        }
        let delay = {
            let mut next = self.next.lock().await;
            let now = Instant::now();
            let start = (*next).max(now);
            *next = start + Duration::from_secs_f64(bytes as f64 / limit as f64);
            start.saturating_duration_since(now)
        };
        tokio::select! {_ = cancel.cancelled()=>anyhow::bail!("Загрузка приостановлена"),_ = sleep(delay)=>Ok(())}
    }
}

// Each async file operation schedules blocking work. Batch large local media copies.
pub(crate) async fn copy_file(
    input: tokio::fs::File,
    output: &mut tokio::fs::File,
) -> std::io::Result<u64> {
    let mut reader = tokio::io::BufReader::with_capacity(512 * 1024, input);
    tokio::io::copy_buf(&mut reader, output).await
}

pub async fn get_response(
    client: &Client,
    url: &str,
    headers: &BTreeMap<String, String>,
    cancel: &CancellationToken,
) -> Result<Response> {
    get_response_with_cookies(client, url, headers, &[], cancel).await
}

pub async fn get_response_with_cookies(
    client: &Client,
    url: &str,
    headers: &BTreeMap<String, String>,
    cookies: &[videodock_media::ScopedCookie],
    cancel: &CancellationToken,
) -> Result<Response> {
    let source = videodock_media::validate_url(url)?;
    let mut current = source.clone();
    for _ in 0..10 {
        let scoped =
            videodock_media::request_headers(headers, source.as_str(), current.as_str(), cookies)?;
        let mut attempt = 0;
        let response = loop {
            let mut request = client.get(current.clone());
            for (name, value) in &scoped {
                request = request.header(name, value);
            }
            let result = tokio::select! {
                _ = cancel.cancelled() => anyhow::bail!("Загрузка приостановлена"),
                result = request.send() => result,
            };
            let retry = attempt < 2
                && match &result {
                    Ok(response) => {
                        matches!(response.status().as_u16(), 429 | 500 | 502 | 503 | 504)
                    }
                    Err(error) => error.is_timeout() || error.is_connect(),
                };
            if !retry {
                break result.map_err(|error| {
                    anyhow::anyhow!(
                        "Ошибка соединения с медиасервером: {}",
                        if error.is_timeout() {
                            "таймаут"
                        } else {
                            "соединение прервано"
                        }
                    )
                })?;
            }
            let delay = result
                .as_ref()
                .ok()
                .and_then(|response| response.headers().get(reqwest::header::RETRY_AFTER))
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok())
                .map(|seconds| Duration::from_secs(seconds.min(30)))
                .unwrap_or_else(|| Duration::from_millis(250 << attempt));
            drop(result);
            tokio::select! {
                _ = cancel.cancelled() => anyhow::bail!("Загрузка приостановлена"),
                _ = sleep(delay) => {},
            }
            attempt += 1;
        };
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .context("Переадресация без Location")?;
            current = videodock_media::validate_url(response.url().join(location)?.as_str())?;
        } else {
            return Ok(response);
        }
    }
    anyhow::bail!("Слишком много перенаправлений медиасервера")
}

pub async fn download(
    client: &Client,
    url: &str,
    headers: &BTreeMap<String, String>,
    path: &Path,
    cancel: &CancellationToken,
    limiter: &Limiter,
    on_progress: Arc<dyn Fn(Progress) + Send + Sync>,
) -> Result<()> {
    download_with_cookies(
        client,
        url,
        headers,
        &[],
        path,
        cancel,
        limiter,
        on_progress,
    )
    .await
}

#[allow(clippy::too_many_arguments)] // Request scope and cancellation stay explicit at this boundary.
pub async fn download_with_cookies(
    client: &Client,
    url: &str,
    headers: &BTreeMap<String, String>,
    cookies: &[videodock_media::ScopedCookie],
    path: &Path,
    cancel: &CancellationToken,
    limiter: &Limiter,
    on_progress: Arc<dyn Fn(Progress) + Send + Sync>,
) -> Result<()> {
    videodock_media::validate_url(url)?;
    let mut offset = tokio::fs::metadata(path)
        .await
        .map(|m| m.len())
        .unwrap_or_default();
    let mut original = offset;
    let started = Instant::now();
    let metadata_path = path.with_extension("http.json");
    let mut saved_etag = tokio::fs::read(&metadata_path)
        .await
        .ok()
        .and_then(|data| serde_json::from_slice::<serde_json::Value>(&data).ok())
        .and_then(|data| data["etag"].as_str().map(str::to_owned));
    let full_range = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("range"))
        .and_then(|(_, value)| value.strip_prefix("bytes=0-"))
        .filter(|end| end.is_empty() || end.parse::<u64>().is_ok());
    let chunked = full_range.is_some();
    let mut full_size = full_range
        .and_then(|end| end.parse::<u64>().ok())
        .and_then(|end| end.checked_add(1));
    let mut headers = headers.clone();
    headers.insert("Accept-Encoding".into(), "identity".into());
    // YouTube audio CDN rejects even 4 MiB ranges while the matching video accepts them.
    const CHUNK_SIZE: u64 = 1024 * 1024;
    let mut confirmed_total = None;
    let mut body_retries = 0;
    let mut last = Instant::now() - Duration::from_secs(1);
    let mut output = None;
    let mut written_etag = None;
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    loop {
        ensure!(!cancel.is_cancelled(), "Загрузка приостановлена");
        let mut request_headers = headers.clone();
        let requested_end = if chunked && full_size.is_none_or(|total| offset < total) {
            Some(
                offset
                    .saturating_add(CHUNK_SIZE - 1)
                    .min(full_size.unwrap_or(u64::MAX).saturating_sub(1)),
            )
        } else {
            None
        };
        if chunked || offset > 0 {
            request_headers.retain(|name, _| !name.eq_ignore_ascii_case("range"));
            request_headers.insert(
                "Range".into(),
                format!(
                    "bytes={offset}-{}",
                    requested_end.map(|end| end.to_string()).unwrap_or_default()
                ),
            );
            if offset > 0
                && let Some(etag) = &saved_etag
            {
                request_headers.insert("If-Range".into(), etag.clone());
            }
        }
        let mut response =
            get_response_with_cookies(client, url, &request_headers, cookies, cancel).await?;
        let status = response.status();
        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            let remote = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("bytes */"))
                .and_then(|value| value.parse::<u64>().ok());
            if offset > 0
                && offset == original
                && confirmed_total.is_none()
                && remote != Some(offset)
            {
                // A refreshed media lease may select a shorter rendition; replace only after a valid full response.
                offset = 0;
                original = 0;
                saved_etag = None;
                continue;
            }
            ensure!(
                remote == Some(offset)
                    && offset > 0
                    && confirmed_total.is_none_or(|total| total == offset),
                "Сервер не подтвердил размер частичного файла"
            );
            return Ok(());
        }
        if status == StatusCode::FORBIDDEN {
            return Err(MediaForbidden.into());
        }
        ensure!(
            status.is_success(),
            "Медиасервер вернул HTTP {}",
            status.as_u16()
        );
        let append = offset > 0 && status == StatusCode::PARTIAL_CONTENT;
        let etag = response
            .headers()
            .get(ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        if append {
            ensure!(
                saved_etag
                    .as_ref()
                    .is_none_or(|old| etag.as_ref() == Some(old)),
                "Сервер изменил содержимое частичного файла"
            );
        }
        let mut response_end = None;
        let total = if status == StatusCode::PARTIAL_CONTENT {
            let range = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .context("Ответ 206 без Content-Range")?;
            let (span, total) = range
                .strip_prefix("bytes ")
                .and_then(|value| value.split_once('/'))
                .context("Неверный Content-Range")?;
            let (start, end) = span.split_once('-').context("Неверный диапазон")?;
            let (start, end) = (start.parse::<u64>()?, end.parse::<u64>()?);
            ensure!(
                start == offset && end >= start,
                "Сервер прислал другой диапазон, частичный файл сохранён"
            );
            ensure!(
                requested_end.is_none_or(|requested| end <= requested),
                "Сервер превысил запрошенный диапазон"
            );
            response_end = Some(end.checked_add(1).context("Слишком большой диапазон")?);
            let total = total
                .parse::<u64>()
                .context("Сервер не сообщил полный размер медиапотока")?;
            ensure!(end < total, "Неверный размер Content-Range");
            let total = Some(total);
            ensure!(
                confirmed_total.is_none_or(|previous| total == Some(previous)),
                "Сервер изменил размер частичного файла"
            );
            total
        } else {
            offset = 0;
            response
                .headers()
                .get(CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse().ok())
        };
        // A validated sequence of ranges shares one file handle and validator.
        // Reopen on a full response so stale bytes are always truncated.
        if written_etag.as_ref() != Some(&etag) {
            tokio::fs::write(
                &metadata_path,
                serde_json::to_vec(&serde_json::json!({"etag":etag}))?,
            )
            .await?;
            written_etag = Some(etag.clone());
        }
        if output.is_none() || !append {
            let file = OpenOptions::new()
                .create(true)
                .write(true)
                .append(append)
                .truncate(!append)
                .open(path)
                .await?;
            output = Some(BufWriter::with_capacity(64 * 1024, file));
        }
        let file = output.as_mut().context("Файл загрузки не открыт")?;
        let mut interrupted = false;
        loop {
            let chunk = tokio::select! {_=cancel.cancelled()=>{file.flush().await?;anyhow::bail!("Загрузка приостановлена")},
            next=response.chunk()=>match next { Ok(chunk) => chunk, Err(_) => { interrupted = true; break; } }};
            let Some(chunk) = chunk else { break };
            ensure!(
                response_end.is_none_or(|end| (chunk.len() as u64) <= end.saturating_sub(offset)),
                "Сервер превысил запрошенный диапазон"
            );
            if let Err(error) = limiter.wait(chunk.len() as u64, cancel).await {
                file.flush().await?;
                return Err(error);
            }
            file.write_all(&chunk).await?;
            offset += chunk.len() as u64;
            if last.elapsed() >= Duration::from_millis(200) {
                on_progress(Progress {
                    downloaded: offset,
                    total,
                    speed: offset.saturating_sub(original) as f64
                        / started.elapsed().as_secs_f64().max(0.001),
                });
                last = Instant::now();
            }
        }
        file.flush().await?;
        if interrupted {
            ensure!(
                (offset == 0 || total.is_some()) && body_retries < 3,
                "Поток медиа прерван"
            );
            body_retries += 1;
            confirmed_total = total;
            saved_etag = etag;
            tokio::select! {
                _ = cancel.cancelled() => anyhow::bail!("Загрузка приостановлена"),
                _ = sleep(Duration::from_millis(250 << (body_retries - 1))) => {},
            }
            continue;
        }
        ensure!(
            response_end.is_none_or(|end| offset == end),
            "Медиапоток завершился до получения диапазона"
        );
        on_progress(Progress {
            downloaded: offset,
            total,
            speed: offset.saturating_sub(original) as f64
                / started.elapsed().as_secs_f64().max(0.001),
        });
        // Some servers cap even open-ended resume requests at a single fragment.
        if status == StatusCode::PARTIAL_CONTENT && total.is_some_and(|total| offset < total) {
            full_size = total;
            confirmed_total = total;
            saved_etag = etag;
            continue;
        }
        ensure!(
            total.is_none_or(|total| offset == total),
            "Медиапоток завершился до получения всего файла"
        );
        return Ok(());
    }
}
