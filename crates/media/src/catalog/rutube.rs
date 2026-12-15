use super::*;

const MOSFILM: &str = "www.mosfilm.ru";

fn video_id(url: &Url) -> Option<&str> {
    if !matches!(url.host_str(), Some("rutube.ru" | "www.rutube.ru")) {
        return None;
    }
    let path = url.path().trim_end_matches('/');
    let id = path
        .strip_prefix("/video/")
        .or_else(|| path.strip_prefix("/play/embed/"))
        .or_else(|| path.strip_prefix("/shorts/"))?;
    (id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit())).then_some(id)
}

fn parse(url: &Url, id: &str, data: &Value) -> Result<Media> {
    ensure!(data["video_id"] == id, "RUTUBE вернул другой ролик");
    ensure!(
        data["has_video"] == true
            && data["is_hidden"] == false
            && data["is_adult"] != true
            && data["drm_token"].is_null()
            && data["is_paid"] != true
            && data["is_live"] != true,
        "RUTUBE: нет доступного публичного видео"
    );
    let address = crate::validate_url(&text(&data["video_balancer"], "m3u8"))?;
    ensure!(
        address.scheme() == "https"
            && address
                .host_str()
                .is_some_and(|host| domain(host, "rutube.ru") || domain(host, "rtbcdn.ru")),
        "RUTUBE: неизвестный адрес медиапотока"
    );
    let mut media = base_media(url);
    media.id = id.to_owned();
    media.title = text(data, "title");
    media.channel_id = uint(&data["author"]["id"])
        .map(|n| n.to_string())
        .unwrap_or_default();
    media.channel_title = text(&data["author"], "name");
    media.thumbnail = text(data, "thumbnail_url");
    media.duration = number(&data["duration"])
        .filter(|n| *n > 0.)
        .map(|ms| ms / 1000.);
    media.formats.push(format(
        url,
        "hls",
        address.as_str(),
        "application/vnd.apple.mpegurl",
        false,
    )?);
    finish(media)
}

fn movie_pages(html: &str) -> Vec<String> {
    let doc = Html::parse_document(html);
    let links = Selector::parse("a[href]").unwrap();
    let mut urls = Vec::new();
    for path in doc.select(&links).filter_map(|n| n.value().attr("href")) {
        if let Some(slug) = path.trim_end_matches('/').strip_prefix("/cinema/films/")
            && !slug.is_empty()
            && slug
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            && !urls.iter().any(|u| u == path)
        {
            urls.push(path.to_owned());
            if urls.len() == 3 {
                break;
            }
        }
    }
    urls
}

fn player(html: &str, film: &Value, seconds: &[f64]) -> Option<(Url, f64)> {
    let doc = Html::parse_document(html);
    let tabs = Selector::parse("[data-tab-src]").unwrap();
    let sources = doc
        .select(&tabs)
        .filter_map(|node| node.value().attr("data-tab-src"))
        .collect::<Vec<_>>();
    let mut videos = sources
        .iter()
        .filter_map(|s| Url::parse(s).ok())
        .filter(|url| url.scheme() == "https" && video_id(url).is_some());
    let video = videos.next()?;
    if videos.next().is_some() {
        return None;
    }
    for claim in film["claims"]["P1651"].as_array()? {
        if claim["rank"] == "deprecated" {
            continue;
        }
        let Some(id) = youtube_full_id(claim) else {
            continue;
        };
        let embed = format!("https://www.youtube.com/embed/{id}");
        if !sources.contains(&embed.as_str()) {
            continue;
        }
        if let Some(runtime) = claim["qualifiers"]["P2047"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|q| &q["datavalue"]["value"])
            .filter(|v| v["unit"] == "http://www.wikidata.org/entity/Q11574")
            .filter_map(|v| number(&v["amount"]))
            .find(|n| *n >= 1200. && seconds.iter().any(|film| (film - *n).abs() <= film * 0.05))
        {
            return Some((video, runtime));
        }
    }
    None
}

impl Catalog {
    pub(super) async fn rutube(&self, url: &Url) -> Result<Media> {
        let id =
            video_id(url).ok_or_else(|| anyhow!("RUTUBE: укажите ссылку на отдельное видео"))?;
        let endpoint = Url::parse(&format!(
            "https://rutube.ru/api/play/options/{id}/?format=json"
        ))?;
        parse(url, id, &self.get_json(endpoint).await?)
    }

    pub(super) async fn mosfilm(&self, film: &Value, seconds: &[f64]) -> Result<Option<Media>> {
        let Some(title) = film["labels"]["ru"]["value"]
            .as_str()
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };
        let search = api_url("https://www.mosfilm.ru/search/", &[("search", title)])?;
        let fetch = async |url: &Url| -> Result<String> {
            let response = self.source_get(url, url, &Auth::default()).await?;
            ensure!(
                response.url().scheme() == "https" && response.url().host_str() == Some(MOSFILM),
                "Не удалось проверить страницу студии"
            );
            body(response).await
        };
        for path in movie_pages(&fetch(&search).await?) {
            let page = search.join(&path)?;
            let Some((url, runtime)) = player(&fetch(&page).await?, film, seconds) else {
                continue;
            };
            let media = self.rutube(&url).await?;
            if media.channel_id == "25963146"
                && youtube_discovered_full_film(&media, &[runtime])
                && media
                    .title
                    .to_lowercase()
                    .starts_with(&title.to_lowercase())
            {
                return Ok(Some(media));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn public_video_requires_matching_id_and_unprotected_source() {
        let id = "a1234567890123456789012345678901";
        let url = Url::parse(&format!("https://rutube.ru/video/{id}/?from=share")).unwrap();
        assert_eq!(video_id(&url), Some(id));
        assert!(
            video_id(&Url::parse(&format!("https://rutube.ru.example.org/video/{id}")).unwrap())
                .is_none()
        );
        let mut data = json!({"video_id":id,"has_video":true,"is_hidden":false,"duration":15500,
            "author":{"id":234},"video_balancer":{"m3u8":"https://bl.rutube.ru/play.m3u8"}});
        let media = parse(&url, id, &data).unwrap();
        assert_eq!(media.duration, Some(15.5));
        assert_eq!(media.formats[0].protocol, crate::Protocol::Hls);
        assert!(parse(&url, "other", &data).is_err());
        data["drm_token"] = json!("protected");
        assert!(parse(&url, id, &data).is_err());
        data["drm_token"] = Value::Null;
        data["video_balancer"]["m3u8"] = json!("https://bl.rutube.ru.example.org/file");
        assert!(parse(&url, id, &data).is_err());
    }
    #[test]
    fn studio_lookup_rejects_unrelated_films_and_runtime_mismatches() {
        let html = r#"<a href="/cinema/films/valid/"></a><a href="/cinema/films/../"></a><a href="//other.net/"></a>"#;
        assert_eq!(movie_pages(html), vec!["/cinema/films/valid/"]);
        let page = r#"<div data-tab-src="https://www.youtube.com/embed/abcdefghijk"></div><div data-tab-src="https://rutube.ru/play/embed/0123456789abcdef0123456789abcdef/"></div>"#;
        let film = json!({"claims":{"P1651":[{"mainsnak":{"datavalue":{"value":"abcdefghijk"}},"qualifiers":{"P2047":[{"datavalue":{"value":{"amount":"+5551.0","unit":"http://www.wikidata.org/entity/Q11574"}}}]}}]}});
        assert_eq!(player(page, &film, &[5820.]).unwrap().1, 5551.);
        assert!(player(page, &film, &[3000.]).is_none());
        assert!(player(&page.replace("abcdefghijk", "another_id1"), &film, &[5820.]).is_none());
        assert!(player(&page.repeat(2), &film, &[5820.]).is_none());
    }
}
