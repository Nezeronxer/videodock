use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command};
use tokio_util::sync::CancellationToken;
use url::Url;
use videodock_media::{Format, Media, sabr::validate_url};

fn param(url: &Url, key: &str) -> Option<String> {
    url.query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

// The same itag can identify several dubs or edits. Compare the provider's rendition metadata.
fn replace_url(format: &mut Format, candidates: &[Value], allow_audio_variant: bool) -> bool {
    if allow_audio_variant && replace_url(format, candidates, false) {
        return true;
    }
    let Ok(original) = validate_url(&format.url) else {
        return false;
    };
    let Some(total) = format.size.filter(|n| *n > 0) else {
        return false;
    };
    let keys = ["itag", "clen", "lmt", "xtags"];
    let identity = keys.map(|key| param(&original, key));
    if identity[..3].iter().any(Option::is_none)
        || identity[1].as_deref().and_then(|s| s.parse().ok()) != Some(total)
    {
        return false;
    }
    for candidate in candidates {
        if candidate["protocol"] != "https"
            || !matches!(
                candidate.get("has_drm"),
                None | Some(Value::Null | Value::Bool(false))
            )
        {
            continue;
        }
        let Some(url) = candidate["url"].as_str().and_then(|s| validate_url(s).ok()) else {
            continue;
        };
        let candidate_identity = keys.map(|key| param(&url, key));
        let exact = candidate_identity == identity;
        let original_tags = identity[3].as_deref().unwrap_or_default();
        let candidate_tags = candidate_identity[3].as_deref().unwrap_or_default();
        let without_drc = original_tags.split(':').filter(|tag| *tag != "drc=1").collect::<Vec<_>>().join(":");
        let variant = allow_audio_variant && format.has_audio() && !format.has_video()
            && original_tags.split(':').any(|tag| tag == "drc=1")
            && without_drc == candidate_tags
            && candidate_identity[0] == identity[0]
            && candidate_identity[2].is_some()
            && candidate["language"].as_str() == format.audio_language.as_deref();
        let candidate_size = candidate_identity[1].as_deref().and_then(|size| size.parse::<u64>().ok());
        if !exact && !(variant && candidate_size.is_some_and(|size| size > 0)
            && candidate["filesize"].as_u64() == candidate_size) {
            continue;
        }
        let total = if exact { total } else { candidate_size.unwrap() };
        format.size = Some(total);
        format.sabr = None;
        format.url = url.into();
        format.cookies.clear();
        format.headers.clear();
        for key in ["User-Agent", "Accept", "Accept-Language"] {
            if let Some(value) = candidate["http_headers"][key].as_str() {
                format.headers.insert(key.into(), value.into());
            }
        }
        format
            .headers
            .insert("Range".into(), format!("bytes=0-{}", total - 1));
        return true;
    }
    false
}

pub(super) async fn refresh(
    media: &mut Media,
    proxy: Option<&str>,
    allow_audio_variant: bool,
    cancel: &CancellationToken,
) -> Result<()> {
    let id = &media.id;
    ensure!(
        id.len() == 11
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
        "Некорректный идентификатор YouTube"
    );
    let mut command = Command::new(crate::platform::media_tool("yt-dlp"));
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    command
        .args([
            "--ignore-config",
            "--no-plugin-dirs",
            "--no-cache-dir",
            "--no-playlist",
            "--no-warnings",
            "--skip-download",
            "--dump-single-json",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(any(windows, target_os = "macos"))]
    {
        let deno = crate::platform::media_tool("deno");
        if deno.is_file() {
            let mut runtime = std::ffi::OsString::from("deno:");
            runtime.push(deno);
            command.arg("--js-runtimes").arg(runtime);
        }
    }
    // Keep proxy credentials out of argv. Only the application's selected route applies.
    for key in [
        "http_proxy",
        "HTTP_PROXY",
        "https_proxy",
        "HTTPS_PROXY",
        "all_proxy",
        "ALL_PROXY",
        "no_proxy",
        "NO_PROXY",
    ] {
        command.env_remove(key);
    }
    if let Some(proxy) = proxy {
        command.env("https_proxy", proxy).env("http_proxy", proxy);
    } else {
        command.args(["--proxy", ""]);
    }
    let mut child = command
        .arg("--")
        .arg(format!("https://www.youtube.com/watch?v={id}"))
        .spawn()
        .context("Запасной загрузчик yt-dlp недоступен")?;
    let stdout = child.stdout.take().context("Нет вывода yt-dlp")?;
    let read = async {
        const LIMIT: u64 = 16 * 1024 * 1024;
        let mut bytes = Vec::new();
        stdout.take(LIMIT + 1).read_to_end(&mut bytes).await?;
        ensure!(bytes.len() as u64 <= LIMIT, "Слишком большой ответ yt-dlp");
        ensure!(
            child.wait().await?.success(),
            "yt-dlp не получил публичные потоки YouTube"
        );
        let data: Value = serde_json::from_slice(&bytes).context("Некорректный ответ yt-dlp")?;
        ensure!(
            data["id"].as_str() == Some(id.as_str()),
            "yt-dlp вернул другой ролик"
        );
        let formats = data["formats"]
            .as_array()
            .context("yt-dlp не вернул форматы")?;
        for f in &mut media.formats {
            ensure!(
                replace_url(f, formats, allow_audio_variant),
                "yt-dlp не нашёл выбранную дорожку YouTube"
            );
        }
        media.cookies.clear();
        Ok(())
    };
    tokio::select! {
        _ = cancel.cancelled() => anyhow::bail!("Загрузка приостановлена"),
        result = tokio::time::timeout(Duration::from_secs(90), read) => result.context("Истекло время ожидания yt-dlp")?,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn automatic_audio_can_use_same_language_without_drc() {
        let mut format = Format {
            id: "251:ru.4".into(), size: Some(100),
            audio_codec: Some("opus".into()), audio_language: Some("ru".into()),
            url: "https://first.googlevideo.com/videoplayback?itag=251&clen=100&lmt=42&xtags=acont%3Doriginal%3Adrc%3D1%3Alang%3Dru".into(),
            ..Default::default()
        };
        let candidate = json!({"url":"https://second.googlevideo.com/videoplayback?itag=251&clen=120&lmt=43&xtags=acont%3Doriginal%3Alang%3Dru", "protocol":"https", "language":"ru", "filesize":120});
        assert!(!replace_url(&mut format, std::slice::from_ref(&candidate), false));
        let mut wrong_language = candidate.clone();
        wrong_language["language"] = json!("en");
        assert!(!replace_url(&mut format, &[wrong_language], true));
        assert!(replace_url(&mut format, &[candidate], true));
        assert_eq!(format.size, Some(120));
        assert_eq!(format.headers["Range"], "bytes=0-119");
    }

    #[test]
    fn refresh_keeps_the_exact_rendition_and_only_accepts_public_cdn_urls() {
        let mut format = Format {
            id: "140:en-US.10".into(),
            size: Some(100),
            url: "https://first.googlevideo.com/videoplayback?itag=140&clen=100&lmt=42".into(),
            ..Default::default()
        };
        let candidate = |url: &str| json!({"url":url, "protocol":"https", "http_headers":{"User-Agent":"test","Cookie":"excluded"}});
        let original = format.url.clone();
        for url in [
            "https://second.googlevideo.com/videoplayback?itag=140&clen=100&lmt=41",
            "https://second.googlevideo.com.example.org/videoplayback?itag=140&clen=100&lmt=42",
        ] {
            assert!(!replace_url(&mut format, &[candidate(url)], false));
            assert_eq!(format.url, original);
        }
        let fresh = "https://second.googlevideo.com/videoplayback?itag=140&clen=100&lmt=42";
        assert!(replace_url(&mut format, &[candidate(fresh)], false));
        assert_eq!(format.url, fresh);
        assert_eq!(format.headers["Range"], "bytes=0-99");
        assert!(!format.headers.contains_key("Cookie"));
    }
}
