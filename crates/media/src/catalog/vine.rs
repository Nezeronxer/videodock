use super::*;

fn post_id(url: &Url) -> Option<&str> {
    if !matches!(url.host_str(), Some("vine.co" | "www.vine.co")) {
        return None;
    }
    let id = url.path().strip_prefix("/v/")?.split('/').next()?;
    (id.len() == 11 && id.bytes().all(|c| c.is_ascii_alphanumeric())).then_some(id)
}

fn original(value: &Value) -> Option<Url> {
    let url = crate::validate_url(value.as_str()?).ok()?;
    // Never send the user URL or arbitrary query parameters to the archive.
    (matches!(url.host_str(), Some("mtc.cdn.vine.co" | "v.cdn.vine.co"))
        && url.port().is_none()
        && url.fragment().is_none()
        && url.path().ends_with(".mp4")
        && url.query_pairs().all(|(key, _)| key == "versionId"))
    .then_some(url)
}

fn snapshot(original: &Url, data: &Value) -> Option<String> {
    let capture = &data["archived_snapshots"]["closest"];
    let stamp = capture["timestamp"].as_str()?;
    if capture["available"] != true
        || uint(&capture["status"]) != Some(200)
        || stamp.len() != 14
        || !stamp.bytes().all(|v| v.is_ascii_digit())
    {
        return None;
    }
    let playback = crate::validate_url(capture["url"].as_str()?).ok()?;
    if playback.host_str() != Some("web.archive.org") || playback.port().is_some() {
        return None;
    }
    let prefix = format!("/web/{stamp}/");
    let source = playback
        .as_str()
        .strip_prefix(&playback.origin().ascii_serialization())?
        .strip_prefix(&prefix)?;
    let mut expected = original.clone();
    expected.set_scheme("https").ok()?;
    if source != original.as_str() && source != expected.as_str() {
        return None;
    }
    Some(format!("https://web.archive.org/web/{stamp}id_/{source}"))
}

impl Catalog {
    pub(super) async fn vine(&self, url: &Url) -> Result<Media> {
        let id = post_id(url).ok_or_else(|| anyhow!("Vine закрыт. Нужна ссылка на отдельный ролик из архива."))?;
        let post = self
            .get_json(Url::parse(&format!(
                "https://archive.vine.co/posts/{id}.json"
            ))?)
            .await?;
        let link = crate::validate_url(&text(&post, "permalinkUrl"))?;
        ensure!(
            post_id(&link) == Some(id),
            "Vine: архив вернул другую запись"
        );
        for field in ["videoUrl", "videoLowURL"] {
            let Some(file) = original(&post[field]) else {
                continue;
            };
            let api = api_url(
                "https://archive.org/wayback/available",
                &[("url", file.as_str())],
            )?;
            let data = self.get_json(api).await?;
            if let Some(target) = snapshot(&file, &data) {
                let mut media = base_media(url);
                media.id = id.into();
                media.title = format!(
                    "{} [Vine]",
                    post["description"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(id)
                );
                media.channel_title = text(&post, "username");
                media
                    .formats
                    .push(format(url, field, &target, "video/mp4", false)?);
                return finish(media);
            }
        }
        bail!("Vine: архивная копия ролика не найдена")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_archived_version_of_the_requested_file_is_accepted() {
        let file = original(&json!("http://mtc.cdn.vine.co/v/videos/a.mp4?versionId=1")).unwrap();
        let mut answer = json!({"archived_snapshots":{"closest":{"available":true,"status":"200","timestamp":"20140601071527",
            "url":"http://web.archive.org/web/20140601071527/https://mtc.cdn.vine.co/v/videos/a.mp4?versionId=1"}}});
        assert_eq!(
            snapshot(&file, &answer).unwrap(),
            "https://web.archive.org/web/20140601071527id_/https://mtc.cdn.vine.co/v/videos/a.mp4?versionId=1"
        );
        for bad in [
            "https://web.archive.org/web/20140601071527/https://mtc.cdn.vine.co/v/videos/a.mp4?versionId=2",
            "https://web.archive.org.invalid/web/20140601071527/https://mtc.cdn.vine.co/v/videos/a.mp4?versionId=1",
        ] {
            answer["archived_snapshots"]["closest"]["url"] = json!(bad);
            assert!(snapshot(&file, &answer).is_none());
        }
        assert!(original(&json!("https://mtc.cdn.vine.co/v/a.mp4?token=private")).is_none());
        assert!(original(&json!("https://other.invalid/a.mp4")).is_none());
        assert!(post_id(&Url::parse("https://vine.co/v/b55LOA1dgJU/").unwrap()).is_some());
        assert!(post_id(&Url::parse("https://vine.co/v/short").unwrap()).is_none());
    }
}
