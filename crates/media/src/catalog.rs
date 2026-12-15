mod rutube;
mod vine;
use crate::{Auth, Entry, Format, Media, MediaKind, Protocol, ScopedCookie, Subtitle};
use anyhow::{Result, anyhow, bail, ensure};
use regex::Regex;
use reqwest::{Client, Response, StatusCode};
use scraper::{Html, Selector};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    time::Duration,
};
use url::Url;

const DOCUMENT_LIMIT: usize = 8 * 1024 * 1024;
const ENTRY_LIMIT: usize = 10_000;
const APP_UA: &str = "VideoDock/0.2";
const UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/132.0.0.0 Safari/537.36";

pub struct Catalog {
    http: Client,
    media_http: Client,
    proxy: Option<String>,
}

impl Catalog {
    pub fn new(proxy: Option<&str>) -> Result<Self> {
        Self::with_proxy(proxy, false)
    }
    pub fn new_automatic(proxy: Option<&str>) -> Result<Self> {
        Self::with_proxy(proxy, true)
    }
    fn with_proxy(proxy: Option<&str>, automatic: bool) -> Result<Self> {
        let proxy = proxy
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned);
        let dns = crate::dns::resolver(proxy.is_none())?;
        let builder = || -> Result<reqwest::ClientBuilder> {
            let mut builder = crate::http_builder()
                .dns_resolver(dns.clone())
                .default_headers(reqwest::header::HeaderMap::from_iter([(
                    reqwest::header::ACCEPT,
                    reqwest::header::HeaderValue::from_static("*/*"),
                )]))
                .pool_max_idle_per_host(4)
                .pool_idle_timeout(Duration::from_secs(45))
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .user_agent(UA)
                .connect_timeout(Duration::from_secs(30));
            if let Some(value) = &proxy {
                let mut proxy =
                    reqwest::Proxy::all(value).map_err(|_| anyhow!("Некорректный адрес прокси"))?;
                if automatic {
                    proxy = proxy.no_proxy(reqwest::NoProxy::from_string(
                        "localhost,.localhost,127.0.0.0/8,::1",
                    ));
                }
                builder = builder.proxy(proxy);
            }
            Ok(builder)
        };
        Ok(Self {
            http: builder()?
                .timeout(Duration::from_secs(30))
                .build()
                .map_err(|_| anyhow!("Не удалось создать HTTP клиент"))?,
            // Long media responses need an idle timeout, not a total download deadline.
            media_http: builder()?
                .read_timeout(Duration::from_secs(30))
                .build()
                .map_err(|_| anyhow!("Не удалось создать HTTP клиент"))?,
            proxy,
        })
    }
    pub fn client(&self) -> Client {
        self.media_http.clone()
    }
    pub async fn search(&self, value: &str, auth: &Auth) -> Result<Media> {
        crate::youtube::YouTube::new(self.proxy.as_deref())
            .await?
            .search(value, auth)
            .await
    }
    pub async fn inspect(&self, value: &str, auth: &Auth) -> Result<Media> {
        self.inspect_inner(value, auth, 0).await
    }

    async fn inspect_inner(&self, value: &str, auth: &Auth, depth: u8) -> Result<Media> {
        ensure!(depth < 4, "Слишком много вложенных медиаплееров");
        let url = crate::validate_url(value)?;
        ensure!(
            !auth.cookie_header.chars().any(|ch| ch.is_control()),
            "Недопустимый Cookie-заголовок"
        );
        let host = url.host_str().unwrap_or_default();
        if domain(host, "netflix.com") || domain(host, "kinopoisk.ru") {
            return self.open_film(&url).await;
        }
        if domain(host, "youtube.com") || host == "youtu.be" || domain(host, "youtube-nocookie.com")
        {
            return crate::youtube::YouTube::new(self.proxy.as_deref())
                .await?
                .inspect(value, auth)
                .await;
        }
        if matches!(host, "rutube.ru" | "www.rutube.ru") {
            return self.rutube(&url).await;
        }
        if domain(host, "vine.co") {
            return self.vine(&url).await;
        }
        if domain(host, "vimeo.com") {
            return self.vimeo(&url, auth).await;
        }
        if domain(host, "dailymotion.com") || host == "dai.ly" {
            return self.dailymotion(&url, auth).await;
        }
        if domain(host, "soundcloud.com") {
            return self.soundcloud(&url, auth).await;
        }
        if domain(host, "flickr.com") || host == "flic.kr" {
            return self.flickr(&url, auth).await;
        }
        if domain(host, "tumblr.com") {
            return self.tumblr(&url, auth, depth).await;
        }
        if domain(host, "twitch.tv") {
            return self.twitch(&url).await;
        }
        if domain(host, "bilibili.com") || host == "b23.tv" {
            return self.bilibili(&url, auth).await;
        }
        if domain(host, "rumble.com") {
            return self.rumble(&url, auth).await;
        }
        if domain(host, "bitchute.com") {
            return self.bitchute(&url).await;
        }
        if domain(host, "nicovideo.jp") || host == "nico.ms" {
            return self.niconico(&url, auth).await;
        }
        if domain(host, "likee.video") || domain(host, "likee.com") || domain(host, "likeevideo.ru")
        {
            return self.likee(&url, auth).await;
        }
        if matches!(host, "tv.naver.com" | "tv.naver.tv" | "m.tv.naver.com")
            || naver_clip_id(&url).is_some()
        {
            return self.naver(&url, auth).await;
        }
        let mut response = self.source_get(&url, &url, auth).await?;
        let tiktok_cookie = if domain(host, "tiktok.com") && auth.cookie_header.is_empty() {
            issued_cookie(
                response.url(),
                response.headers(),
                "tt_chain_token",
                "tiktok.com",
            )
        } else {
            None
        };
        let final_url = response.url().clone();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if is_media_type(&content_type) {
            return Ok(direct_media(
                &final_url,
                &content_type,
                response.content_length(),
            ));
        }
        if direct_extension(&final_url) {
            let size = response.content_length();
            // A network chunk can end in the middle of the file signature.
            let mut sample = Vec::new();
            while sample.len() < 4096 && !media_signature(&sample) {
                let Some(chunk) = response
                    .chunk()
                    .await
                    .map_err(|_| anyhow!("Не удалось проверить прямую медиассылку"))?
                else {
                    break;
                };
                sample.extend_from_slice(&chunk[..chunk.len().min(4096 - sample.len())]);
            }
            ensure!(
                media_signature(&sample),
                "Прямая ссылка не вернула узнаваемый медиаконтейнер или манифест"
            );
            return Ok(direct_media(&final_url, &content_type, size));
        }
        let text = body(response).await?;
        if text
            .trim_start_matches('\u{feff}')
            .lines()
            .next()
            .is_some_and(|s| s.trim() == "#EXTM3U")
        {
            return Ok(direct_media(
                &final_url,
                "application/vnd.apple.mpegurl",
                None,
            ));
        }
        if domain(host, "tiktok.com") {
            let mut media = parse_tiktok(&final_url, &text)?;
            let cookie = if auth.cookie_header.is_empty() {
                tiktok_cookie
            } else {
                let anonymous = self.source_get(&url, &url, &Auth::default()).await?;
                issued_cookie(
                    anonymous.url(),
                    anonymous.headers(),
                    "tt_chain_token",
                    "tiktok.com",
                )
            };
            if let Some(cookie) = cookie {
                for stream in &mut media.formats {
                    if Url::parse(&stream.url).ok().is_some_and(|target| {
                        target.scheme() == "https"
                            && domain(target.host_str().unwrap_or_default(), "tiktok.com")
                    }) {
                        stream.cookies.push(cookie.clone());
                    }
                }
            }
            return Ok(media);
        }
        if domain(host, "facebook.com") || domain(host, "fb.watch") {
            if let Ok(media) = parse_facebook(&final_url, &text) {
                return Ok(media);
            }
            let mut embed = Url::parse("https://www.facebook.com/plugins/video.php")?;
            embed
                .query_pairs_mut()
                .append_pair("href", final_url.as_str());
            let page = body(self.source_get(&embed, &embed, &Auth::default()).await?).await?;
            let mut media = parse_facebook(&final_url, &page)?;
            media.title = meta(&text, "og:title").unwrap_or(media.title);
            media.thumbnail = meta(&text, "og:image").unwrap_or(media.thumbnail);
            return Ok(media);
        }
        if let Some((title, publisher, aggregator)) = videohub_embed(&text)? {
            let mut api = Url::parse("https://plapi.cdnvideohub.com/api/v1/player/sv/playlist")?;
            api.query_pairs_mut()
                .append_pair("pub", &publisher.to_string())
                .append_pair("id", &title.to_string())
                .append_pair("aggr", &aggregator);
            let playlist = self.get_json(api).await?;
            ensure!(
                playlist["isSerial"] != true,
                "Для сериала нужна ссылка на отдельную серию"
            );
            let items = playlist["items"]
                .as_array()
                .ok_or_else(|| anyhow!("Плеер не вернул варианты видео"))?;
            ensure!(
                items.len() <= ENTRY_LIMIT,
                "Плеер вернул слишком много вариантов видео"
            );
            let video = items
                .iter()
                .find_map(|item| uint(&item["vkId"]).filter(|id| *id > 0))
                .ok_or_else(|| anyhow!("Плеер не предоставил доступное видео"))?;
            let video_api = Url::parse(&format!(
                "https://plapi.cdnvideohub.com/api/v1/player/sv/video/{video}"
            ))?;
            // Delivery URLs bind to the requesting User-Agent; keep it identical to media requests.
            let data = json_response(
                self.source_get(&video_api, &video_api, &Auth::default())
                    .await?,
            )
            .await?;
            return parse_videohub(&final_url, &playlist, &data);
        }
        let media = parse_html(&final_url, &text)?;
        if !media.formats.is_empty() || !media.entries.is_empty() {
            return finish(media);
        }
        if let Some(embed) = embedded_player(&final_url, &text) {
            return Box::pin(self.inspect_inner(embed.as_str(), &Auth::default(), depth + 1)).await;
        }
        bail!(
            "На странице нет доступных HTML5/JSON-LD медиапотоков; для этого сайта нужен отдельный экстрактор"
        )
    }

    async fn source_get(&self, url: &Url, origin: &Url, auth: &Auth) -> Result<Response> {
        let mut current = url.clone();
        for _ in 0..6 {
            let mut request = self.http.get(current.clone());
            if direct_extension(&current) {
                request = request.header(reqwest::header::USER_AGENT, APP_UA);
            }
            if same_origin(&current, origin) && !auth.cookie_header.is_empty() {
                request = request.header(reqwest::header::COOKIE, &auth.cookie_header);
            }
            let response = metadata_get(
                request,
                cfg!(target_os = "android") && auth.cookie_header.is_empty(),
            )
            .await;
            let response = response.map_err(|error| {
                #[cfg(target_os = "android")]
                if domain(current.host_str().unwrap_or_default(), "tiktok.com") {
                    return anyhow!(
                        "Не удалось подключиться к TikTok. Проверьте доступность сайта в этой сети."
                    );
                }
                anyhow::Error::new(error.without_url())
                    .context("Не удалось открыть страницу: проверьте сеть и прокси")
            })?;
            if response.status().is_redirection() {
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| anyhow!("Сайт вернул перенаправление без адреса"))?;
                current = crate::validate_url(
                    current
                        .join(location)
                        .map_err(|_| anyhow!("Неверное перенаправление"))?
                        .as_str(),
                )?;
                continue;
            }
            check_status(response.status())?;
            return Ok(response);
        }
        bail!("Слишком много перенаправлений")
    }
    async fn get_json(&self, url: Url) -> Result<Value> {
        let request = self.http.get(url).header("User-Agent", APP_UA);
        let response = metadata_get(request, cfg!(target_os = "android"))
            .await
            .map_err(|_| anyhow!("Не удалось запросить публичный API сервиса"))?;
        json_response(response).await
    }
    async fn tmdb_duration(&self, film: &Value) -> Option<f64> {
        let claims = film["claims"]["P4947"].as_array()?;
        if claims.len() != 1 {
            return None;
        }
        let id = claims[0]["mainsnak"]["datavalue"]["value"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 12 && id.bytes().all(|b| b.is_ascii_digit()))?;
        let mut url = Url::parse(&format!("https://www.themoviedb.org/movie/{id}")).ok()?;
        for _ in 0..3 {
            let response = self.http.get(url.clone())
                .header(reqwest::header::USER_AGENT, APP_UA)
                .send().await.ok()?;
            if response.status().is_redirection() {
                let location = response.headers().get(reqwest::header::LOCATION)?.to_str().ok()?;
                url = url.join(location).ok()?;
                if url.scheme() != "https"
                    || url.host_str() != Some("www.themoviedb.org")
                    || url.port_or_known_default() != Some(443)
                    || !url.username().is_empty()
                    || url.password().is_some()
                {
                    return None;
                }
                continue;
            }
            check_status(response.status()).ok()?;
            return tmdb_duration_from_html(&body(response).await.ok()?, id);
        }
        None
    }
    async fn open_film(&self, origin: &Url) -> Result<Media> {
        let host = origin.host_str().unwrap_or_default();
        let parts: Vec<_> = origin.path_segments().into_iter().flatten().collect();
        let (property, id) = if domain(host, "netflix.com") {
            let index = parts
                .iter()
                .position(|part| *part == "title" || *part == "watch");
            (
                "P1874",
                index.and_then(|index| parts.get(index + 1)).copied(),
            )
        } else {
            let index = parts.iter().position(|part| *part == "film");
            (
                "P2603",
                index.and_then(|index| parts.get(index + 1)).copied(),
            )
        };
        let id = id
            .filter(|id| !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit()))
            .ok_or_else(|| anyhow!("Нужна ссылка на отдельный фильм"))?;
        let query = format!(
            "SELECT DISTINCT ?film WHERE {{ ?film wdt:{property} \"{id}\"; wdt:P31/wdt:P279* wd:Q11424. }} LIMIT 2"
        );
        let mut address = Url::parse("https://query.wikidata.org/sparql")?;
        address
            .query_pairs_mut()
            .append_pair("query", &query)
            .append_pair("format", "json");
        let response = self.get_json(address).await?;
        let matches = response["results"]["bindings"]
            .as_array()
            .ok_or_else(|| anyhow!("Wikidata не вернула данные о фильме"))?;
        ensure!(
            matches.len() == 1,
            "Фильм не найден однозначно в открытом каталоге"
        );
        let entity = matches[0]["film"]["value"]
            .as_str()
            .unwrap_or_default()
            .strip_prefix("http://www.wikidata.org/entity/")
            .filter(|id| id.starts_with('Q') && id[1..].bytes().all(|b| b.is_ascii_digit()))
            .ok_or_else(|| anyhow!("Wikidata вернула неверный идентификатор"))?;
        let data = self
            .get_json(Url::parse(&format!(
                "https://www.wikidata.org/wiki/Special:EntityData/{entity}.json"
            ))?)
            .await?;
        let film = &data["entities"][entity];
        let minutes: Vec<f64> = film["claims"]["P2047"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|claim| {
                let value = &claim["mainsnak"]["datavalue"]["value"];
                let amount = value["amount"].as_str()?.parse::<f64>().ok()?;
                match value["unit"].as_str()? {
                    "http://www.wikidata.org/entity/Q7727" => Some(amount),
                    "http://www.wikidata.org/entity/Q11574" => Some(amount / 60.0),
                    _ => None,
                }
            })
            .filter(|minutes| (1.0..=600.0).contains(minutes))
            .collect();
        let title = film["labels"]["en"]["value"]
            .as_str()
            .or_else(|| film["labels"]["ru"]["value"].as_str())
            .or_else(|| film["labels"]["mul"]["value"].as_str())
            .or_else(|| {
                film["labels"].as_object()?.values().find_map(|label| {
                    label["value"].as_str().filter(|value| !value.trim().is_empty())
                })
            })
            .unwrap_or(id);
        let share_alike = film["claims"]["P275"]
            .as_array()
            .is_some_and(|claims| claims.iter().any(|claim| {
                claim["mainsnak"]["datavalue"]["value"]["id"].as_str() == Some("Q18199165")
            }));
        for claim in film["claims"]["P724"]
            .as_array()
            .into_iter()
            .flatten()
            .take(20)
        {
            let Some(archive_id) =
                claim["mainsnak"]["datavalue"]["value"]
                    .as_str()
                    .filter(|value| {
                        !value.is_empty()
                            && value.len() <= 100
                            && value
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                    })
            else {
                continue;
            };
            let address = Url::parse(&format!("https://archive.org/metadata/{archive_id}"))?;
            if let Ok(metadata) = self.get_json(address).await
                && let Some(media) = minutes.iter().find_map(|minutes| {
                    open_archive_film(origin, archive_id, title, minutes * 60.0, &metadata, share_alike)
                })
            {
                return Ok(media);
            }
        }
        let commons_by_3 = film["claims"]["P275"].as_array().is_some_and(|claims| {
            claims.iter().any(|claim| claim["rank"] != "deprecated"
                && claim["mainsnak"]["datavalue"]["value"]["id"] == "Q14947546")
        });
        let mut tmdb_duration = None;
        let mut tmdb_checked = false;
        for claim in film["claims"]["P10"]
            .as_array()
            .into_iter()
            .flatten()
            .take(20)
        {
            let full = claim["qualifiers"]["P3831"].is_null()
                || claim["qualifiers"]["P3831"]
                    .as_array()
                    .is_some_and(|values| {
                        values.iter().any(|value| {
                            value["datavalue"]["value"]["id"].as_str() == Some("Q89347362")
                        })
                    });
            let Some(name) = claim["mainsnak"]["datavalue"]["value"]
                .as_str()
                .filter(|name| {
                    let name = name.to_ascii_lowercase();
                    full && (name.ends_with(".webm") || name.ends_with(".ogv"))
                })
            else {
                continue;
            };
            let mut address = Url::parse("https://commons.wikimedia.org/w/api.php")?;
            address
                .query_pairs_mut()
                .append_pair("action", "query")
                .append_pair("titles", &format!("File:{name}"))
                .append_pair("prop", "videoinfo")
                .append_pair("viprop", "url|size|metadata|extmetadata|derivatives")
                .append_pair("format", "json");
            if let Ok(data) = self.get_json(address).await {
                if let Some(media) = minutes.iter().find_map(|minutes| {
                    open_commons_film(origin, name, title, minutes * 60.0, &data, commons_by_3)
                }) {
                    return Ok(media);
                }
                if !claim["qualifiers"]["P3831"].is_null() {
                    if !tmdb_checked {
                        tmdb_duration = self.tmdb_duration(film).await;
                        tmdb_checked = true;
                    }
                    if let Some(duration) = tmdb_duration
                        && let Some(media) = open_commons_film(origin, name, title, duration, &data, commons_by_3)
                    {
                        return Ok(media);
                    }
                }
            }
        }
        ensure!(
            !minutes.is_empty(),
            "Не удалось подтвердить длительность фильма"
        );
        {
            let seconds: Vec<_> = minutes.iter().map(|minutes| minutes * 60.0).collect();
            if film["claims"]["P272"].as_array().is_some_and(|studios| {
                studios.iter().any(|studio| {
                    studio["rank"] != "deprecated"
                        && studio["mainsnak"]["datavalue"]["value"]["id"] == "Q141336"
                })
            }) && let Ok(Some(mut media)) = self.mosfilm(film, &seconds).await
            {
                media.url = origin.to_string();
                media.title.push_str(" [RUTUBE]");
                return Ok(media);
            }
            let mut channels = Vec::new();
            for property in ["P750", "P272"] {
                for claim in film["claims"][property]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(10)
                {
                    let Some(id) = claim["mainsnak"]["datavalue"]["value"]["id"]
                        .as_str()
                        .filter(|id| {
                            id.starts_with('Q')
                                && id.len() > 1
                                && id[1..].bytes().all(|b| b.is_ascii_digit())
                        })
                    else {
                        continue;
                    };
                    let Ok(data) = self
                        .get_json(Url::parse(&format!(
                            "https://www.wikidata.org/wiki/Special:EntityData/{id}.json"
                        ))?)
                        .await
                    else {
                        continue;
                    };
                    channels.extend(
                        data["entities"][id]["claims"]["P2397"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|channel| {
                                channel["mainsnak"]["datavalue"]["value"]
                                    .as_str()
                                    .map(str::to_owned)
                            }),
                    );
                }
            }
            if !channels.is_empty() {
                let youtube = crate::youtube::YouTube::new(self.proxy.as_deref()).await?;
                let parts = youtube_parts(film, &channels, &seconds);
                let youtube_claims = youtube_claims_to_inspect(film, parts.as_deref().unwrap_or(&[]));
                let mut inspected = Vec::new();
                for claim in &youtube_claims {
                    let id = youtube_full_id(claim).expect("filtered YouTube ID");
                    let address = format!("https://www.youtube.com/watch?v={id}");
                    if let Ok(mut media) = youtube.inspect(&address, &Auth::default()).await {
                        if youtube_film_matches(claim, &media, &channels, &seconds) {
                            media.verified_youtube = media.duration.map(|duration| crate::VerifiedYoutube {
                                id: media.id.clone(), channel: media.channel_id.clone(), duration,
                            });
                            media.url = origin.to_string();
                            media.title = format!("{title} [YouTube]");
                            media.description = format!(
                                "Открытая копия: YouTube ({id}); канал подтверждён через Wikidata."
                            );
                            return Ok(media);
                        }
                        inspected.push(media);
                    }
                }
                if let Some(parts) = parts {
                    let mut entries = Vec::new();
                    for (index, (id, channel, duration)) in parts.iter().enumerate() {
                        let Some(media) = inspected.iter().find(|media| {
                            media.id == *id
                                && media.channel_id == *channel
                                && !media.formats.is_empty()
                                && media.duration.is_some_and(|actual| {
                                    (actual - duration).abs() <= (duration * 0.02).max(3.0)
                                })
                        }) else {
                            break;
                        };
                        entries.push(Entry {
                            id: id.clone(),
                            url: format!("https://www.youtube.com/watch?v={id}"),
                            title: format!("{title} - часть {}", index + 1),
                            duration: media.duration,
                            thumbnail: media.thumbnail.clone(),
                        });
                    }
                    if entries.len() == parts.len() {
                        let mut media = base_media(origin);
                        media.kind = MediaKind::Playlist;
                        media.title = format!("{title} [YouTube, {} частей]", parts.len());
                        media.description =
                            "Открытая копия: YouTube; канал подтверждён через Wikidata.".into();
                        media.duration = Some(parts.iter().map(|part| part.2).sum());
                        media.entries = entries;
                        return Ok(media);
                    }
                }
                if let Some(media) = self
                        .discover_youtube_film(origin, film, &youtube, &channels, &seconds)
                        .await?
                {
                    return Ok(media);
                }
            }
        }
        bail!("Для этого фильма не найдена проверенная открытая полная копия")
    }

    async fn discover_youtube_film(
        &self,
        origin: &Url,
        film: &Value,
        youtube: &crate::youtube::YouTube,
        channels: &[String],
        durations: &[f64],
    ) -> Result<Option<Media>> {
        let mut titles = Vec::new();
        for language in ["ru", "en"] {
            if let Some(label) = film["labels"][language]["value"].as_str() {
                titles.push(label.to_owned());
            }
            titles.extend(
                film["aliases"][language]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|alias| alias["value"].as_str().map(str::to_owned)),
            );
        }
        let Some(year) = film["claims"]["P577"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|claim| claim["mainsnak"]["datavalue"]["value"]["time"].as_str())
            .filter_map(|date| date.strip_prefix('+')?.get(..4))
            .filter(|year| year.bytes().all(|byte| byte.is_ascii_digit()))
            .min()
        else {
            return Ok(None);
        };
        let Some(director) = film["claims"]["P57"][0]["mainsnak"]["datavalue"]["value"]["id"]
            .as_str()
            .filter(|id| {
                id.starts_with('Q') && id.len() > 1 && id[1..].bytes().all(|b| b.is_ascii_digit())
            })
        else {
            return Ok(None);
        };
        let director = self
            .get_json(Url::parse(&format!(
                "https://www.wikidata.org/wiki/Special:EntityData/{director}.json"
            ))?)
            .await?["entities"][director]
            .clone();
        let directors: Vec<&str> = ["ru", "en"]
            .into_iter()
            .filter_map(|language| {
                director["labels"][language]["value"]
                    .as_str()
                    .and_then(director_surname)
            })
            .collect();
        if titles.is_empty() || directors.is_empty() {
            return Ok(None);
        }
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let previous_year = youtube_linked_previous_year(film, &titles, &directors, year);
        let matches_title = |value: &str| {
            youtube_discovered_title_matches(value, &titles, &directors, year)
                || previous_year.as_deref().is_some_and(|previous| {
                    youtube_discovered_title_matches(value, &titles, &directors, previous)
                })
        };
        let results = youtube
            .search_first(&format!("{} {year} {}", titles[0], directors[0]))
            .await?;
        let mut discovered = json!({"claims":{"P1651":[]}});
        let mut verified = Vec::new();
        let mut seen = HashSet::new();
        for entry in results {
            if !seen.insert(entry.id.clone())
                || !matches_title(&entry.title)
            {
                continue;
            }
            let Ok(media) = youtube.inspect(&entry.url, &Auth::default()).await else {
                continue;
            };
            if media.id != entry.id
                || !channels.contains(&media.channel_id)
                || media.formats.is_empty()
                || !matches_title(&media.title)
            {
                continue;
            }
            let Some(duration) = media
                .duration
                .filter(|duration| duration.is_finite() && *duration > 0.0)
            else {
                continue;
            };
            discovered["claims"]["P1651"].as_array_mut().unwrap().push(json!({
                "mainsnak":{"datavalue":{"value":media.id}},
                "qualifiers":{
                    "P1810":[{"datavalue":{"value":media.title}}],
                    "P2397":[{"datavalue":{"value":media.channel_id}}],
                    "P2047":[{"datavalue":{"value":{"amount":duration.to_string(),"unit":"http://www.wikidata.org/entity/Q11574"}}}]
                }
            }));
            verified.push(media);
        }
        let full: Vec<_> = verified
            .iter()
            .filter(|media| youtube_discovered_full_film(media, durations))
            .collect();
        if full.len() == 1 {
            let mut media = full[0].clone();
            media.verified_youtube = media.duration.map(|duration| crate::VerifiedYoutube {
                id: media.id.clone(), channel: media.channel_id.clone(), duration,
            });
            media.url = origin.to_string();
            media.title = format!("{} [YouTube]", titles[0]);
            media.description = "Открытая копия: YouTube; поиск по названию, году и режиссёру, канал подтверждён через Wikidata.".into();
            return Ok(Some(media));
        }
        if !full.is_empty() {
            return Ok(None);
        }
        let Some(parts) = youtube_parts(&discovered, channels, durations) else {
            return Ok(None);
        };
        let mut media = base_media(origin);
        media.kind = MediaKind::Playlist;
        media.title = format!("{} [YouTube, {} частей]", titles[0], parts.len());
        media.description = "Открытая копия: YouTube; поиск по названию, году и режиссёру, канал подтверждён через Wikidata.".into();
        media.duration = Some(parts.iter().map(|part| part.2).sum());
        media.entries = parts
            .into_iter()
            .enumerate()
            .map(|(index, (id, _, duration))| Entry {
                thumbnail: verified
                    .iter()
                    .find(|media| media.id == id)
                    .map(|media| media.thumbnail.clone())
                    .unwrap_or_default(),
                url: format!("https://www.youtube.com/watch?v={id}"),
                id,
                title: format!("{} - часть {}", titles[0], index + 1),
                duration: Some(duration),
            })
            .collect();
        Ok(Some(media))
    }
    async fn post_json(&self, url: &str, value: &Value) -> Result<Value> {
        let response = self
            .http
            .post(url)
            .header("User-Agent", "VideoDock/0.2")
            .json(value)
            .send()
            .await
            .map_err(|_| anyhow!("Не удалось запросить публичный API сервиса"))?;
        json_response(response).await
    }
}

fn director_surname(name: &str) -> Option<&str> {
    name.split(',').next()?.split_whitespace().last()
}

fn youtube_linked_previous_year(
    film: &Value,
    titles: &[&str],
    directors: &[&str],
    year: &str,
) -> Option<String> {
    let previous = year.parse::<u16>().ok()?.checked_sub(1)?.to_string();
    film["claims"]["P1651"]
        .as_array()?
        .iter()
        .flat_map(|claim| claim["qualifiers"]["P1810"].as_array().into_iter().flatten())
        .any(|name| {
            name["datavalue"]["value"].as_str().is_some_and(|name| {
                youtube_discovered_title_matches(name, titles, directors, &previous)
            })
        })
        .then_some(previous)
}

fn youtube_discovered_full_film(media: &Media, durations: &[f64]) -> bool {
    let excluded = Regex::new(
        r"(?i)(?:^|[^\pL\pN])(?:трейлер|трейлеры|фрагмент|отрывок|часть|серия|trailer|clip|excerpt|part|episode)(?:$|[^\pL\pN])|(?:^|[^\pL\pN])[0-9]{1,2}(?:-я)?\s+(?:серия|часть)(?:$|[^\pL\pN])",
    )
    .expect("valid film exclusion regex");
    !excluded.is_match(&media.title)
        && media.duration.is_some_and(|actual| {
            actual.is_finite()
                && durations.iter().any(|expected| {
                    expected.is_finite()
                        && *expected >= 1200.0
                        && (actual - expected).abs() <= (expected * 0.02).max(3.0)
                })
        })
}

fn youtube_discovered_title_matches(
    value: &str,
    titles: &[&str],
    directors: &[&str],
    year: &str,
) -> bool {
    let words = |value: &str| -> Vec<String> {
        value
            .split(|character: char| !character.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let value = words(value);
    value.iter().any(|word| word == year)
        && directors
            .iter()
            .any(|director| {
                let director = director.to_lowercase();
                value.contains(&director)
                    || ((director.ends_with("ский") || director.ends_with("цкий"))
                        && director.strip_suffix("ий").is_some_and(|stem| {
                            value.iter().any(|word| word == &format!("{stem}ого"))
                        }))
            })
        && titles.iter().any(|title| {
            let title = words(title);
            // shortcut: short titles cannot be identified reliably, use stronger metadata to support them.
            title.iter().map(|word| word.chars().count()).sum::<usize>() >= 4
                && value.windows(title.len()).any(|window| window == title)
        })
}

fn tmdb_duration_from_html(html: &str, id: &str) -> Option<f64> {
    let document = Html::parse_document(html);
    let selector = Selector::parse("script[type='application/ld+json']").ok()?;
    let pattern = Regex::new(r"^PT(?:(\d{1,2})H)?(?:(\d{1,2})M)?(?:(\d{1,2})S)?$").ok()?;
    let mut durations = Vec::new();
    for script in document.select(&selector) {
        let Ok(value) = serde_json::from_str::<Value>(&script.text().collect::<String>()) else {
            continue;
        };
        let Some(url) = value["url"].as_str().and_then(|url| Url::parse(url).ok()) else {
            continue;
        };
        let Some(part) = url.path_segments().and_then(|mut parts| {
            (parts.next() == Some("movie")).then(|| parts.next()).flatten()
        }) else {
            continue;
        };
        if value["@type"] != "Movie"
            || url.scheme() != "https"
            || url.host_str() != Some("www.themoviedb.org")
            || !(part == id || part.strip_prefix(id).is_some_and(|suffix| suffix.starts_with('-')))
        {
            continue;
        }
        let Some(captures) = value["duration"].as_str().and_then(|v| pattern.captures(v)) else {
            continue;
        };
        let component = |index| captures.get(index).and_then(|v| v.as_str().parse::<u32>().ok()).unwrap_or(0);
        let seconds = component(1) * 3600 + component(2) * 60 + component(3);
        if (60..=36000).contains(&seconds) {
            durations.push(seconds);
        }
    }
    (durations.len() == 1).then(|| f64::from(durations[0]))
}

fn youtube_claims_to_inspect<'a>(
    film: &'a Value,
    parts: &[(String, String, f64)],
) -> Vec<&'a Value> {
    let claims = film["claims"]["P1651"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|claim| youtube_full_id(claim).is_some());
    let mut selected: Vec<_> = claims.clone().take(10).collect();
    for part in parts {
        if !selected
            .iter()
            .any(|claim| youtube_full_id(claim) == Some(part.0.as_str()))
            && let Some(claim) = claims
                .clone()
                .find(|claim| youtube_full_id(claim) == Some(part.0.as_str()))
        {
            selected.push(claim);
        }
    }
    selected
}

fn youtube_parts(
    film: &Value,
    channels: &[String],
    durations: &[f64],
) -> Option<Vec<(String, String, f64)>> {
    let number = Regex::new(
        r"(?i)(?:^|[\s,(])(?:([0-9]{1,2})(?:-я)?\s+(?:серия|часть)\b|(?:episode|part)\s+([0-9]{1,2})\b)",
    )
    .ok()?;
    let high_resolution = Regex::new(r"(?i)(?:^|[^\pL\pN])4[kк](?:[^\pL\pN]|$)").ok()?;
    let mut versions: BTreeMap<bool, BTreeMap<u8, (String, String, f64)>> = BTreeMap::new();
    for claim in film["claims"]["P1651"].as_array()? {
        if !claim["qualifiers"]["P3831"].is_null() {
            continue;
        }
        let Some(id) = youtube_full_id(claim) else {
            continue;
        };
        let Some(name) = claim["qualifiers"]["P1810"][0]["datavalue"]["value"].as_str() else {
            continue;
        };
        let Some(index) = number
            .captures(name)
            .and_then(|capture| capture.get(1).or_else(|| capture.get(2)))
            .and_then(|number| number.as_str().parse::<u8>().ok())
        else {
            continue;
        };
        let Some(channel) = claim["qualifiers"]["P2397"][0]["datavalue"]["value"]
            .as_str()
            .filter(|channel| channels.iter().any(|known| known == channel))
        else {
            continue;
        };
        if index > 10 || index == 0 {
            return None;
        }
        let value = &claim["qualifiers"]["P2047"][0]["datavalue"]["value"];
        let Some(duration) = value["amount"]
            .as_str()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|duration| (1200.0..=18000.0).contains(duration))
        else {
            continue;
        };
        if value["unit"].as_str() != Some("http://www.wikidata.org/entity/Q11574") {
            continue;
        }
        if versions
            .entry(high_resolution.is_match(name))
            .or_default()
            .insert(index, (id.to_owned(), channel.to_owned(), duration))
            .is_some()
        {
            return None;
        }
    }
    let parts = versions.values().next()?;
    if parts.len() < 2
        || parts.keys().copied().ne(1..=parts.len() as u8)
        || versions
            .values()
            .any(|version| version.keys().ne(parts.keys()))
    {
        return None;
    }
    let parts: Vec<_> = parts.values().cloned().collect();
    let total: f64 = parts.iter().map(|part| part.2).sum();
    if parts.iter().any(|part| part.1 != parts[0].1)
        || parts
            .iter()
            .enumerate()
            .any(|(index, part)| parts[..index].iter().any(|other| other.0 == part.0))
        || !durations
            .iter()
            .any(|duration| (total - duration).abs() <= duration * 0.10)
    {
        return None;
    }
    Some(parts)
}

fn youtube_full_id(claim: &Value) -> Option<&str> {
    let full = claim["qualifiers"]["P3831"].is_null()
        || claim["qualifiers"]["P3831"]
            .as_array()
            .is_some_and(|values| {
                values
                    .iter()
                    .any(|value| value["datavalue"]["value"]["id"].as_str() == Some("Q133105529"))
            });
    claim["mainsnak"]["datavalue"]["value"]
        .as_str()
        .filter(|id| {
            full && id.len() == 11
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        })
}

fn youtube_film_matches(
    claim: &Value,
    media: &Media,
    channels: &[String],
    durations: &[f64],
) -> bool {
    let version_durations: Vec<f64> = claim["qualifiers"]["P2047"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|value| {
            let value = &value["datavalue"]["value"];
            (value["unit"].as_str() == Some("http://www.wikidata.org/entity/Q11574"))
                .then(|| value["amount"].as_str()?.parse::<f64>().ok())
                .flatten()
        })
        .filter(|version| {
            durations
                .iter()
                .any(|film| (version - film).abs() <= film * 0.05)
        })
        .collect();
    let explicitly_full = !claim["qualifiers"]["P3831"].is_null();
    youtube_full_id(claim) == Some(media.id.as_str())
        && !media.formats.is_empty()
        && channels.contains(&media.channel_id)
        && (claim["qualifiers"]["P2397"].is_null()
            || claim["qualifiers"]["P2397"]
                .as_array()
                .is_some_and(|values| {
                    values.iter().any(|value| {
                        value["datavalue"]["value"].as_str() == Some(media.channel_id.as_str())
                    })
                }))
        && media.duration.is_some_and(|actual| {
            version_durations
                .iter()
                .chain(durations.iter().filter(|_| explicitly_full))
                .any(|expected| (actual - expected).abs() <= (expected * 0.02).max(3.0))
        })
}

fn open_commons_film(
    origin: &Url,
    name: &str,
    title: &str,
    duration: f64,
    data: &Value,
    commons_by_3: bool,
) -> Option<Media> {
    let pages = data["query"]["pages"].as_object()?;
    if pages.len() != 1 {
        return None;
    }
    let page = pages.values().next()?;
    if page["title"].as_str()? != format!("File:{name}") {
        return None;
    }
    let info = page["videoinfo"].as_array()?.first()?;
    let metadata = &info["extmetadata"];
    let credit = match (metadata["License"]["value"].as_str()?, metadata["Copyrighted"]["value"].as_str()?) {
        ("pd", "False") => None,
        ("cc-by-3.0", "True") if commons_by_3 => {
            let license = "https://creativecommons.org/licenses/by/3.0";
            if metadata["LicenseUrl"]["value"].as_str()?.trim_end_matches('/') != license {
                return None;
            }
            let author = metadata["Attribution"]["value"].as_str()?.trim();
            if author.is_empty() || author.len() > 512 || author.contains(['<', '>']) || author.chars().any(char::is_control) {
                return None;
            }
            let mut page = Url::parse("https://commons.wikimedia.org/wiki/").ok()?;
            page.path_segments_mut().ok()?.pop_if_empty().push(&format!("File:{name}"));
            Some(format!("{title} - {author}. CC BY 3.0 {license}/. {page}"))
        }
        _ => return None,
    };
    if number(&info["duration"])
            .is_none_or(|seconds| (seconds - duration).abs() > (duration * 0.02).max(3.0))
    {
        return None;
    }
    let fields = info["metadata"].as_array()?;
    let valid_field = |field: &str| fields.iter().any(|item| {
        item["name"].as_str() == Some(field)
            && item["value"].as_array().is_some_and(|value| !value.is_empty())
    });
    let ogv = name.to_ascii_lowercase().ends_with(".ogv");
    let has_audio = if ogv {
        let streams = fields.iter().find(|item| item["name"] == "streams")?["value"].as_array()?;
        if streams.iter().any(|stream| {
            !stream["value"].as_array().is_some_and(|values| {
                values.iter().any(|field| {
                    field["name"] == "type"
                        && matches!(field["value"].as_str(), Some("Theora" | "Vorbis"))
                })
            })
        }) {
            return None;
        }
        let has_type = |codec: &str| streams.iter().any(|stream| {
            stream["value"].as_array().is_some_and(|values| values.iter().any(|field| {
                field["name"] == "type" && field["value"] == codec
            }))
        });
        if !has_type("Theora") { return None; }
        has_type("Vorbis")
    } else {
        if !valid_field("video")
            || (fields.iter().any(|item| item["name"] == "audio") && !valid_field("audio"))
        {
            return None;
        }
        valid_field("audio")
    };
    let size = uint(&info["size"]).filter(|size| *size > 1_000_000)?;
    let url = Url::parse(info["url"].as_str()?).ok()?;
    if url.scheme() != "https" || url.host_str() != Some("upload.wikimedia.org") {
        return None;
    }
    let mut stream = format(origin, "commons-0", url.as_str(), "video/webm", false).ok()?;
    if !has_audio {
        stream.audio_codec = None;
        stream.silent = true;
    }
    stream.size = Some(size);
    stream.width = uint(&info["width"]).and_then(|value| u32::try_from(value).ok());
    stream.height = uint(&info["height"]).and_then(|value| u32::try_from(value).ok());
    let mut media = base_media(origin);
    media.title = if stream.silent {
        format!("{title} [Wikimedia Commons, без звука]")
    } else {
        format!("{title} [Wikimedia Commons]")
    };
    media.duration = Some(duration);
    media.description = format!(
        "Открытая копия: Wikimedia Commons ({name}); источник определяется через Wikidata."
    );
    media.formats.push(stream);
    if let Some(credit) = credit {
        media.description.push(' ');
        media.description.push_str(&credit);
        media.attribution = Some(credit);
    }
    if has_audio && let Some(path) = url.path().strip_prefix("/wikipedia/commons/")
        && let Some(file) = path.rsplit('/').next()
    {
        for item in info["derivatives"].as_array().into_iter().flatten() {
            let Some(height) = item["height"].as_u64().and_then(|v| u32::try_from(v).ok()).filter(|v| *v > 0) else {
                continue;
            };
            let key = format!("{height}p.vp9.webm");
            let expected = format!("https://upload.wikimedia.org/wikipedia/commons/transcoded/{path}/{file}.{key}");
            if item["transcodekey"] != key || item["type"] != r#"video/webm; codecs="vp9, opus""# || item["src"] != expected {
                continue;
            }
            let mut variant = format(origin, &key, &expected, "video/webm", false).ok()?;
            variant.height = Some(height);
            variant.width = item["width"].as_u64().and_then(|v| u32::try_from(v).ok());
            variant.video_codec = Some("vp9".into());
            variant.audio_codec = Some("opus".into());
            media.formats.push(variant);
        }
    }
    Some(media)
}

fn open_archive_film(
    origin: &Url,
    id: &str,
    title: &str,
    duration: f64,
    data: &Value,
    share_alike: bool,
) -> Option<Media> {
    let license = Url::parse(data["metadata"]["licenseurl"].as_str()?).ok()?;
    let author = data["metadata"]["creator"].as_str().filter(|s| !s.trim().is_empty());
    let by_sa = share_alike && license.path() == "/licenses/by-sa/4.0/" && author.is_some();
    if license.host_str() != Some("creativecommons.org")
        || !(by_sa || matches!(
            license.path(),
            "/publicdomain/mark/1.0/" | "/publicdomain/zero/1.0/" | "/licenses/publicdomain/"
        ))
        || data["metadata"]["identifier"].as_str()? != id
        || data["metadata"]["mediatype"].as_str()? != "movies"
    {
        return None;
    }
    let mut media = base_media(origin);
    media.title = format!("{title} [Internet Archive]");
    media.duration = Some(duration);
    media.description =
        format!("Открытая копия: Internet Archive ({id}); источник определяется через Wikidata.");
    if by_sa {
        media.title = format!("{title} [Internet Archive, CC BY-SA 4.0, {}]", author?);
        media.description.push_str(&format!(
            " Автор: {}; лицензия CC BY-SA 4.0: https://creativecommons.org/licenses/by-sa/4.0/",
            author?
        ));
    }
    for file in data["files"].as_array()? {
        let Some(name) = file["name"]
            .as_str()
            .filter(|name| name.to_ascii_lowercase().ends_with(".mp4"))
        else {
            continue;
        };
        if number(&file["length"])
            .is_none_or(|length| (length - duration).abs() > (duration * 0.02).max(3.0))
        {
            continue;
        }
        let Some(size) = uint(&file["size"]).filter(|size| *size > 1_000_000) else {
            continue;
        };
        if file["private"].as_str() == Some("true") || file["private"] == true {
            continue;
        }
        let mut url = Url::parse("https://archive.org/download/").ok()?;
        url.path_segments_mut()
            .ok()?
            .pop_if_empty()
            .push(id)
            .push(name);
        let mut stream = format(
            origin,
            &format!("archive-{}", media.formats.len()),
            url.as_str(),
            "video/mp4",
            false,
        )
        .ok()?;
        stream.size = Some(size);
        stream.width = uint(&file["width"]).and_then(|value| u32::try_from(value).ok());
        stream.height = uint(&file["height"]).and_then(|value| u32::try_from(value).ok());
        media.formats.push(stream);
    }
    (!media.formats.is_empty()).then_some(media)
}

#[cfg(test)]
mod open_film_tests {
    use super::*;

    #[test]
    fn tmdb_duration_requires_matching_movie_identity_and_unambiguous_duration() {
        let html = r#"<script type="application/ld+json">
            {"@type":"Movie","url":"https://www.themoviedb.org/movie/89059-don-juan","duration":"PT1H52M"}
        </script>"#;
        assert_eq!(tmdb_duration_from_html(html, "89059"), Some(6720.0));
        assert_eq!(tmdb_duration_from_html(html, "8905"), None);
        assert_eq!(tmdb_duration_from_html(&html.replace("www.themoviedb.org", "evil.example"), "89059"), None);
        assert_eq!(tmdb_duration_from_html(&html.replace("PT1H52M", "PT"), "89059"), None);
        assert_eq!(tmdb_duration_from_html(&format!("{html}{html}"), "89059"), None);
    }

    #[tokio::test]
    #[ignore = "public TMDb metadata"]
    async fn tmdb_duration_live() {
        let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
        let catalog = Catalog::new(proxy.as_deref()).unwrap();
        let film = json!({"claims":{"P4947":[{"mainsnak":{"datavalue":{"value":"89059"}}}]}});
        assert_eq!(catalog.tmdb_duration(&film).await, Some(6720.0));
    }

    #[test]
    fn previous_year_requires_matching_linked_title_and_director() {
        let mut film = json!({"claims":{"P1651":[{"qualifiers":{"P1810":[
            {"datavalue":{"value":"Зеркало (реж. Андрей Тарковский, 1974 г.)"}}
        ]}}]}});
        let titles = ["Зеркало"];
        let directors = ["Тарковский"];
        assert_eq!(youtube_linked_previous_year(&film, &titles, &directors, "1975").as_deref(), Some("1974"));
        assert_eq!(youtube_linked_previous_year(&film, &titles, &directors, "1976"), None);
        assert_eq!(youtube_linked_previous_year(&film, &titles, &["Другой"], "1975"), None);
        film["claims"]["P1651"] = json!([]);
        assert_eq!(youtube_linked_previous_year(&film, &titles, &directors, "1975"), None);
    }

    #[test]
    fn discovered_single_film_requires_full_duration_and_no_part_marker() {
        let mut media = Media {
            title: "Мир входящему (реж. Алов, 1961 г.)".into(),
            duration: Some(5327.0),
            ..Default::default()
        };
        assert!(youtube_discovered_full_film(&media, &[5400.0]));
        media.title.push_str(" - 1-я серия");
        assert!(!youtube_discovered_full_film(&media, &[5400.0]));
        media.title = "Мир входящему - трейлер".into();
        assert!(!youtube_discovered_full_film(&media, &[5400.0]));
        media.title = "Мир входящему".into();
        media.duration = Some(4000.0);
        assert!(!youtube_discovered_full_film(&media, &[5400.0]));
    }

    #[test]
    fn discovered_video_requires_matching_title_year_and_director() {
        let titles = ["Анна Каренина", "Anna Karenina"];
        let directors = ["Зархи", "Zarkhi"];
        assert!(youtube_discovered_title_matches(
            "Анна Каренина. 1-я серия (реж. Александр Зархи, 1967 г.)",
            &titles,
            &directors,
            "1967"
        ));
        assert!(youtube_discovered_title_matches(
            "Anna Karenina. Episode 2 (directed by Alexander Zarkhi, 1967)",
            &titles,
            &directors,
            "1967"
        ));
        assert!(!youtube_discovered_title_matches(
            "Анна Каренина. Фильм 1 (реж. Карен Шахназаров, 2017 г.)",
            &titles,
            &directors,
            "1967"
        ));
        assert!(!youtube_discovered_title_matches(
            "Другая Анна Каренина. 1 серия (Зархи, 19670)",
            &titles,
            &directors,
            "1967"
        ));
    }

    #[test]
    fn discovered_video_matches_russian_director_genitive() {
        assert!(youtube_discovered_title_matches(
            "Иваново детство (1962) 4К | фильм Андрея Тарковского",
            &["Иваново детство"],
            &["Тарковский"],
            "1962"
        ));
        assert!(!youtube_discovered_title_matches(
            "Иваново детство (1962) | фильм Андрея Тарковскогоф",
            &["Иваново детство"],
            &["Тарковский"],
            "1962"
        ));
    }

    #[test]
    fn discovered_video_rejects_short_alias_as_generic_word() {
        assert!(!youtube_discovered_title_matches(
            "A different film (Zarkhi, 1967)",
            &["A"],
            &["Zarkhi"],
            "1967"
        ));
    }

    #[test]
    fn youtube_parts_accepts_russian_ordinal_and_english_episode() {
        let film = json!({"claims":{"P1651":[
            {"mainsnak":{"datavalue":{"value":"Y5YutODgC0k"}},"qualifiers":{
                "P1810":[{"datavalue":{"value":"Анна Каренина. 1-я серия (1967)"}}],
                "P2397":[{"datavalue":{"value":"UCEK3tT7DcfWGWJpNEDBdWog"}}],
                "P2047":[{"datavalue":{"value":{"amount":"+4383","unit":"http://www.wikidata.org/entity/Q11574"}}}]}},
            {"mainsnak":{"datavalue":{"value":"x5QdY1HWok0"}},"qualifiers":{
                "P1810":[{"datavalue":{"value":"Anna Karenina. Episode 2 (1967)"}}],
                "P2397":[{"datavalue":{"value":"UCEK3tT7DcfWGWJpNEDBdWog"}}],
                "P2047":[{"datavalue":{"value":{"amount":"+3888","unit":"http://www.wikidata.org/entity/Q11574"}}}]}}
        ]}});
        let channel = "UCEK3tT7DcfWGWJpNEDBdWog".to_owned();
        let parts = youtube_parts(&film, &[channel], &[8220.0]).unwrap();
        assert_eq!(
            parts.iter().map(|part| part.0.as_str()).collect::<Vec<_>>(),
            ["Y5YutODgC0k", "x5QdY1HWok0"]
        );
    }

    #[test]
    fn linked_parts_are_inspected_even_after_ten_other_links() {
        let channel = "UCEK3tT7DcfWGWJpNEDBdWog".to_owned();
        let mut claims: Vec<_> = (0..10)
            .map(|index| json!({"mainsnak":{"datavalue":{"value":format!("other{index:06}")}}}))
            .collect();
        for (id, index) in [("Y5YutODgC0k", 1), ("x5QdY1HWok0", 2)] {
            claims.push(json!({
                "mainsnak":{"datavalue":{"value":id}},
                "qualifiers":{
                    "P1810":[{"datavalue":{"value":format!("Film part {index}")}}],
                    "P2397":[{"datavalue":{"value":channel}}],
                    "P2047":[{"datavalue":{"value":{"amount":"+4000","unit":"http://www.wikidata.org/entity/Q11574"}}}]
                }
            }));
        }
        let film = json!({"claims":{"P1651":claims}});
        let parts = youtube_parts(&film, &[channel], &[8000.0]).unwrap();
        let inspected: Vec<_> = youtube_claims_to_inspect(&film, &parts)
            .into_iter()
            .filter_map(youtube_full_id)
            .collect();
        assert!(inspected.contains(&"Y5YutODgC0k"));
        assert!(inspected.contains(&"x5QdY1HWok0"));
    }

    #[test]
    fn youtube_parts_separates_explicit_4k_versions_without_mixing() {
        let channel = "UCEK3tT7DcfWGWJpNEDBdWog".to_owned();
        let mut film = json!({"claims":{"P1651":[]}});
        for (id, name, seconds) in [
            ("9UGcyweYo2w", "Бег, 1 серия (драма)", 5588),
            ("MbruWic6JzA", "Бег, 2 серия (драма)", 6011),
            ("Vv1SuCgAy40", "Бег, 1 серия (4К, драма)", 5654),
            ("1bSyQDD68rY", "Бег, 2 серия (4К, драма)", 6076),
        ] {
            film["claims"]["P1651"].as_array_mut().unwrap().push(json!({
                "mainsnak":{"datavalue":{"value":id}},
                "qualifiers":{
                    "P1810":[{"datavalue":{"value":name}}],
                    "P2397":[{"datavalue":{"value":channel}}],
                    "P2047":[{"datavalue":{"value":{"amount":seconds.to_string(),"unit":"http://www.wikidata.org/entity/Q11574"}}}]
                }
            }));
        }
        let parts = youtube_parts(&film, std::slice::from_ref(&channel), &[11760.0]).unwrap();
        assert_eq!(
            parts.iter().map(|part| part.0.as_str()).collect::<Vec<_>>(),
            ["9UGcyweYo2w", "MbruWic6JzA"]
        );
        film["claims"]["P1651"].as_array_mut().unwrap().remove(3);
        assert!(youtube_parts(&film, &[channel], &[11760.0]).is_none());
    }

    #[test]
    fn youtube_parts_accepts_complete_four_part_film_but_rejects_missing_part() {
        let channel = "UCEK3tT7DcfWGWJpNEDBdWog".to_owned();
        let mut film = json!({"claims":{"P1651":[]}});
        for (id, index, seconds) in [
            ("UsmBFet9SQU", 1, 3822),
            ("QeHEIxpHuiY", 2, 4273),
            ("46PS3Lb9C00", 3, 4096),
            ("BE2eWF25HtY", 4, 3966),
        ] {
            film["claims"]["P1651"].as_array_mut().unwrap().push(json!({
                "mainsnak":{"datavalue":{"value":id}},
                "qualifiers":{
                    "P1810":[{"datavalue":{"value":format!("Фильм. {index} серия")}}],
                    "P2397":[{"datavalue":{"value":channel}}],
                    "P2047":[{"datavalue":{"value":{"amount":seconds.to_string(),"unit":"http://www.wikidata.org/entity/Q11574"}}}]
                }
            }));
        }
        let parts = youtube_parts(&film, std::slice::from_ref(&channel), &[16800.0]).unwrap();
        assert_eq!(
            parts.iter().map(|part| part.0.as_str()).collect::<Vec<_>>(),
            ["UsmBFet9SQU", "QeHEIxpHuiY", "46PS3Lb9C00", "BE2eWF25HtY"]
        );
        film["claims"]["P1651"].as_array_mut().unwrap().remove(2);
        assert!(youtube_parts(&film, &[channel], &[16800.0]).is_none());
    }

    #[test]
    fn youtube_parts_require_order_same_channel_and_complete_duration() {
        let film = json!({"claims":{"P1651":[
            {"mainsnak":{"datavalue":{"value":"uUVd9j543s8"}},"qualifiers":{
                "P1810":[{"datavalue":{"value":"Фильм, 2 серия"}}],
                "P2397":[{"datavalue":{"value":"UCEK3tT7DcfWGWJpNEDBdWog"}}],
                "P2047":[{"datavalue":{"value":{"amount":"+4887","unit":"http://www.wikidata.org/entity/Q11574"}}}]}},
            {"mainsnak":{"datavalue":{"value":"X7GuhjGZ-xs"}},"qualifiers":{
                "P1810":[{"datavalue":{"value":"Фильм, 1 серия"}}],
                "P2397":[{"datavalue":{"value":"UCEK3tT7DcfWGWJpNEDBdWog"}}],
                "P2047":[{"datavalue":{"value":{"amount":"+4011","unit":"http://www.wikidata.org/entity/Q11574"}}}]}}
        ]}});
        let channel = "UCEK3tT7DcfWGWJpNEDBdWog".to_owned();
        let parts = youtube_parts(&film, &[channel.clone()], &[8400.0]).unwrap();
        assert_eq!(
            parts.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(),
            ["X7GuhjGZ-xs", "uUVd9j543s8"]
        );
        assert!(youtube_parts(&film, &[], &[8400.0]).is_none());
        assert!(youtube_parts(&film, &[channel.clone()], &[15000.0]).is_none());
        let mut other = film.clone();
        other["claims"]["P1651"][0]["qualifiers"]["P1810"][0]["datavalue"]["value"] =
            json!("Фильм, 1 серия");
        assert!(youtube_parts(&other, &[channel.clone()], &[8400.0]).is_none());
        other = film.clone();
        other["claims"]["P1651"][0]["qualifiers"]["P2397"][0]["datavalue"]["value"] =
            json!("UCother");
        assert!(youtube_parts(&other, &[channel], &[8400.0]).is_none());
        let mut third = film.clone();
        let mut third_claim = third["claims"]["P1651"][0].clone();
        third_claim["qualifiers"]["P1810"][0]["datavalue"]["value"] = json!("Фильм, 3 серия");
        third["claims"]["P1651"]
            .as_array_mut()
            .unwrap()
            .extend(std::iter::repeat(json!({})).take(8).chain([third_claim]));
        assert!(youtube_parts(&third, &["UCEK3tT7DcfWGWJpNEDBdWog".into()], &[8400.0]).is_none());
    }

    #[test]
    fn youtube_film_requires_full_role_distributor_channel_and_duration() {
        let claim = json!({
            "mainsnak":{"datavalue":{"value":"uaotkHlHJwo"}},
            "qualifiers":{"P3831":[{"datavalue":{"value":{"id":"Q133105529"}}}],
                          "P2397":[{"datavalue":{"value":"UCpVm7bg6pXKo1Pr6k5kxG9A"}}]}
        });
        let origin = Url::parse("https://www.netflix.com/title/80184131").unwrap();
        let mut media = base_media(&origin);
        media.id = "uaotkHlHJwo".into();
        media.channel_id = "UCpVm7bg6pXKo1Pr6k5kxG9A".into();
        media.duration = Some(6827.0);
        media.formats.push(
            format(
                &origin,
                "1",
                "https://example.com/a.mp4",
                "video/mp4",
                false,
            )
            .unwrap(),
        );
        let channels = vec!["UCpVm7bg6pXKo1Pr6k5kxG9A".to_owned()];
        assert!(youtube_film_matches(&claim, &media, &channels, &[6840.0]));
        let mut other = media.clone();
        other.channel_id = "UCincorrect".into();
        assert!(!youtube_film_matches(&claim, &other, &channels, &[6840.0]));
        other = media.clone();
        other.duration = Some(120.0);
        assert!(!youtube_film_matches(&claim, &other, &channels, &[6840.0]));
        other = media.clone();
        other.formats.clear();
        assert!(!youtube_film_matches(&claim, &other, &channels, &[6840.0]));
        let mut trailer = claim.clone();
        trailer["qualifiers"]["P3831"] = json!([]);
        assert!(!youtube_film_matches(
            &trailer,
            &media,
            &channels,
            &[6840.0]
        ));
        assert!(!youtube_film_matches(&claim, &media, &[], &[6840.0]));
    }

    #[test]
    fn youtube_unlabelled_version_requires_confirmed_runtime_near_film() {
        let claim = json!({
            "mainsnak":{"datavalue":{"value":"2OccZQmxKac"}},
            "qualifiers":{"P2397":[{"datavalue":{"value":"UCEK3tT7DcfWGWJpNEDBdWog"}}],
                "P2047":[{"datavalue":{"value":{"amount":"+5551","unit":"http://www.wikidata.org/entity/Q11574"}}}]}
        });
        let origin = Url::parse("https://www.kinopoisk.ru/film/7724/").unwrap();
        let mut media = base_media(&origin);
        media.id = "2OccZQmxKac".into();
        media.channel_id = "UCEK3tT7DcfWGWJpNEDBdWog".into();
        media.duration = Some(5551.0);
        media.formats.push(
            format(
                &origin,
                "1",
                "https://example.com/a.mp4",
                "video/mp4",
                false,
            )
            .unwrap(),
        );
        let channels = vec![media.channel_id.clone()];
        assert!(youtube_film_matches(&claim, &media, &channels, &[5820.0]));
        let mut no_channel_qualifier = claim.clone();
        no_channel_qualifier["qualifiers"].as_object_mut().unwrap().remove("P2397");
        assert!(youtube_film_matches(&no_channel_qualifier, &media, &channels, &[5820.0]));
        let mut wrong_channel_qualifier = claim.clone();
        wrong_channel_qualifier["qualifiers"]["P2397"][0]["datavalue"]["value"] = json!("UCincorrect");
        assert!(!youtube_film_matches(&wrong_channel_qualifier, &media, &channels, &[5820.0]));
        assert!(!youtube_film_matches(&claim, &media, &channels, &[10000.0]));
        let mut bad = claim.clone();
        bad["qualifiers"]["P2047"][0]["datavalue"]["value"]["unit"] = json!("1");
        assert!(!youtube_film_matches(&bad, &media, &channels, &[5820.0]));
        bad = claim.clone();
        bad["qualifiers"]["P3831"] = json!([{"datavalue":{"value":{"id":"Q622550"}}}]);
        assert!(!youtube_film_matches(&bad, &media, &channels, &[5820.0]));
    }

    #[test]
    fn comma_ordered_director_name_matches_youtube_film_title() {
        let director = director_surname("Самсонов, Самсон Иосифович").unwrap();
        assert!(youtube_discovered_title_matches(
            "Попрыгунья (реж. Самсон Самсонов, 1955)",
            &["Попрыгунья"],
            &[director],
            "1955",
        ));
        assert!(!youtube_discovered_title_matches(
            "Попрыгунья (реж. Иван Петров, 1955)",
            &["Попрыгунья"],
            &[director],
            "1955",
        ));
    }

    #[test]
    fn commons_accepts_ogv_theora_and_vorbis_streams() {
        let origin = Url::parse("https://www.kinopoisk.ru/film/91183/").unwrap();
        let mut data = json!({"query":{"pages":{"1":{
            "title":"File:Film.ogv",
            "videoinfo":[{
                "url":"https://upload.wikimedia.org/wikipedia/commons/film.ogv",
                "duration":5006.0, "size":322864612,
                "extmetadata":{"License":{"value":"pd"},"Copyrighted":{"value":"False"}},
                "metadata":[{"name":"streams","value":[
                    {"name":1,"value":[{"name":"type","value":"Theora"}]},
                    {"name":2,"value":[{"name":"type","value":"Vorbis"}]}
                ]}]
            }]
        }}}});
        let resolve = |data: &Value| open_commons_film(&origin, "Film.ogv", "Film", 5040.0, data, false);
        let media = resolve(&data).unwrap();
        assert_eq!(media.formats[0].ext, "ogv");
        assert!(media.formats[0].has_video());
        assert!(media.formats[0].has_audio());
        let mut unknown_audio = data.clone();
        unknown_audio["query"]["pages"]["1"]["videoinfo"][0]["metadata"][0]["value"][1]["value"][0]["value"] = json!("Speex");
        assert!(resolve(&unknown_audio).is_none());
        data["query"]["pages"]["1"]["videoinfo"][0]["metadata"][0]["value"][0] = json!([]);
        assert!(resolve(&data).is_none());
    }

    #[test]
    fn commons_accepts_video_only_and_marks_it_silent() {
        let origin = Url::parse("https://www.kinopoisk.ru/film/202255/").unwrap();
        let data = json!({"query":{"pages":{"1":{
            "title":"File:Oh Teacher.webm",
            "videoinfo":[{
                "url":"https://upload.wikimedia.org/wikipedia/commons/film.webm",
                "duration":361.928, "size":10000000,
                "extmetadata":{"License":{"value":"pd"},"Copyrighted":{"value":"False"}},
                "metadata":[{"name":"video","value":[{"name":"dataformat","value":"vp8"}]}]
            }]
        }}}});
        let media = open_commons_film(&origin, "Oh Teacher.webm", "Oh Teacher", 360.0, &data, false).unwrap();
        assert!(media.title.contains("без звука"));
        let format = &media.formats[0];
        assert!(format.has_video());
        assert!(!format.has_audio());
        assert_eq!(serde_json::to_value(format).unwrap()["silent"], true);
        assert!(crate::choose_formats(&media.formats, &crate::Selection::default()).is_ok());
        assert!(crate::choose_formats(&media.formats, &crate::Selection {
            media_type: "audio".into(), ..Default::default()
        }).is_err());
    }

    #[test]
    fn commons_requires_full_open_video_with_audio_and_trusted_url() {
        let origin = Url::parse("https://www.netflix.com/title/17512136").unwrap();
        let fixture = json!({"query":{"pages":{"1":{
            "title":"File:Film.webm",
            "videoinfo":[{
                "url":"https://upload.wikimedia.org/wikipedia/commons/film.webm",
                "duration":4496.0, "size":491719376, "width":852, "height":480,
                "extmetadata":{"License":{"value":"pd"},"Copyrighted":{"value":"False"}},
                "metadata":[{"name":"audio","value":[{"name":"dataformat","value":"vorbis"}]},
                            {"name":"video","value":[{"name":"dataformat","value":"vp8"}]}]
            }]
        }}}});
        let resolve = |data: &Value| open_commons_film(&origin, "Film.webm", "Film", 4500.0, data, false);
        assert_eq!(resolve(&fixture).unwrap().formats[0].size, Some(491719376));
        let mut licensed = fixture.clone();
        let info = &mut licensed["query"]["pages"]["1"]["videoinfo"][0];
        info["extmetadata"] = json!({
            "License":{"value":"cc-by-3.0"}, "Copyrighted":{"value":"True"},
            "LicenseUrl":{"value":"https://creativecommons.org/licenses/by/3.0/"},
            "Attribution":{"value":"Test Author"}
        });
        assert!(resolve(&licensed).is_none());
        let by_3 = |data: &Value| open_commons_film(&origin, "Film.webm", "Film", 4500.0, data, true);
        assert!(by_3(&licensed).unwrap().attribution.unwrap().contains("Test Author"));
        for (key, value) in [("LicenseUrl", "https://example.org/by/3.0/"), ("Attribution", ""),
                             ("Attribution", "<a href='/author'>credit</a>"), ("License", "cc-by-nc-3.0")] {
            let mut changed = licensed.clone();
            changed["query"]["pages"]["1"]["videoinfo"][0]["extmetadata"][key]["value"] = json!(value);
            assert!(by_3(&changed).is_none(), "{key}");
        }
        for (pointer, value) in [
            ("/query/pages/1/title", json!("File:Other.webm")),
            ("/query/pages/1/videoinfo/0/duration", json!(90)),
            (
                "/query/pages/1/videoinfo/0/url",
                json!("https://upload.wikimedia.org.evil.test/film.webm"),
            ),
            (
                "/query/pages/1/videoinfo/0/extmetadata/License/value",
                json!("cc-by"),
            ),
            (
                "/query/pages/1/videoinfo/0/extmetadata/Copyrighted/value",
                json!("True"),
            ),
            ("/query/pages/1/videoinfo/0/metadata/0/value", json!([])),
        ] {
            let mut changed = fixture.clone();
            *changed.pointer_mut(pointer).unwrap() = value;
            assert!(resolve(&changed).is_none(), "{pointer}");
        }
    }

    #[test]
    fn public_film_filters_trailers_and_requires_open_license_and_identity() {
        let origin = Url::parse("https://www.kinopoisk.ru/film/8370/").unwrap();
        let fixture = json!({
            "metadata": {
                "identifier": "film",
                "mediatype": "movies",
                "licenseurl": "https://creativecommons.org/publicdomain/mark/1.0/"
            },
            "files": [
                {"name":"trailer.mp4","length":"120","size":"2000000"},
                {"name":"feature film.mp4","length":"5750.46","size":"437653434","height":"240","width":"320"},
                {"name":"restricted.mp4","length":"5750","size":"400000000","private":"true"}
            ]
        });
        let media = open_archive_film(
            &origin,
            "film",
            "Night of the Living Dead",
            5760.0,
            &fixture,
            false,
        )
        .unwrap();
        assert_eq!(media.url, origin.as_str());
        assert_eq!(media.formats.len(), 1);
        assert_eq!(
            media.formats[0].url,
            "https://archive.org/download/film/feature%20film.mp4"
        );
        assert_eq!(media.formats[0].size, Some(437653434));
        assert_eq!(media.duration, Some(5760.0));
        for license in [
            "https://creativecommons.org.evil.test/publicdomain/mark/1.0/",
            "https://example.org/publicdomain/mark/1.0/",
            "https://creativecommons.org/licenses/by-nc/4.0/",
            "",
        ] {
            let mut data = fixture.clone();
            data["metadata"]["licenseurl"] = json!(license);
            assert!(open_archive_film(&origin, "film", "Film", 5760.0, &data, false).is_none());
        }
        assert!(open_archive_film(&origin, "different-film", "Film", 5760.0, &fixture, false).is_none());
        assert!(open_archive_film(&origin, "film", "Film", 7200.0, &fixture, false).is_none());
        let mut licensed = fixture.clone();
        licensed["metadata"]["licenseurl"] = json!("https://creativecommons.org/licenses/by-sa/4.0/");
        assert!(open_archive_film(&origin, "film", "Film", 5760.0, &licensed, true).is_none());
        licensed["metadata"]["creator"] = json!("Creator");
        assert!(open_archive_film(&origin, "film", "Film", 5760.0, &licensed, false).is_none());
        let licensed_media = open_archive_film(&origin, "film", "Film", 5760.0, &licensed, true).unwrap();
        assert!(licensed_media.description.contains("Creator"));
        assert!(licensed_media.description.contains("CC BY-SA 4.0"));
    }
}

// Only anonymous GET requests are safe to repeat here. Respect access denials and Retry-After.
async fn metadata_get(request: reqwest::RequestBuilder, retry: bool) -> reqwest::Result<Response> {
    let next = retry.then(|| request.try_clone()).flatten();
    let response = request.send().await;
    if let Some(next) = next {
        let transient = match &response {
            Ok(r) => matches!(r.status().as_u16(), 500 | 502 | 503 | 504)
                && !r.headers().contains_key(reqwest::header::RETRY_AFTER),
            Err(e) => e.is_timeout() || e.is_connect() || e.is_request(),
        };
        if transient {
            drop(response);
            tokio::time::sleep(Duration::from_millis(600)).await;
            return next.send().await;
        }
    }
    response
}

fn check_status(status: StatusCode) -> Result<()> {
    match status.as_u16() {
        200..=299 => Ok(()),
        #[cfg(target_os = "android")]
        401 | 403 => bail!("Сервис отказал в доступе (HTTP {}).", status.as_u16()),
        #[cfg(not(target_os = "android"))]
        401 | 403 => bail!(
            "Сервис отказал в доступе (HTTP{}): требуется вход, подтверждение браузера или доступ в регионе",
            status.as_u16()
        ),
        429 => bail!("Сервис ограничил частоту запросов; повторите позже"),
        _ => bail!("Сервис вернул HTTP {}", status.as_u16()),
    }
}
async fn body(mut response: Response) -> Result<String> {
    let mut data = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow!("Не удалось прочитать ответ сервиса"))?
    {
        ensure!(
            data.len() + chunk.len() <= DOCUMENT_LIMIT,
            "Ответ сервиса превышает 8 MiB"
        );
        data.extend_from_slice(&chunk);
    }
    String::from_utf8(data).map_err(|_| anyhow!("Ответ сервиса не является UTF-8 документом"))
}
async fn json_response(response: Response) -> Result<Value> {
    check_status(response.status())?;
    serde_json::from_str(&body(response).await?)
        .map_err(|_| anyhow!("Сервис вернул некорректный JSON"))
}
// Only newly issued anonymous delivery leases enter CDN headers; caller Auth is never copied.
fn issued_cookie(
    origin: &Url,
    headers: &reqwest::header::HeaderMap,
    name: &str,
    allowed_domain: &str,
) -> Option<ScopedCookie> {
    if origin.scheme() != "https" || !domain(origin.host_str()?, allowed_domain) {
        return None;
    }
    headers
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .filter(|value| value.len() <= 8192)
        .find_map(|value| {
            let mut parts = value.split(';');
            let pair = parts.next()?.trim();
            let (key, content) = pair.split_once('=')?;
            if key != name || content.is_empty() {
                return None;
            }
            let raw_attributes = parts.map(str::trim).collect::<Vec<_>>();
            let attributes = raw_attributes
                .iter()
                .filter_map(|part| part.split_once('='))
                .collect::<Vec<_>>();
            if attributes
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case("max-age"))
                .and_then(|(_, value)| value.parse::<i64>().ok())
                .is_some_and(|value| value <= 0)
            {
                return None;
            }
            let cookie_domain = attributes
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case("domain"))?
                .1
                .trim_start_matches('.');
            let path = attributes
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case("path"))?
                .1;
            if !cookie_domain.eq_ignore_ascii_case(allowed_domain) || path != "/" {
                return None;
            }
            let max_age = attributes
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case("max-age"))
                .and_then(|(_, value)| value.parse::<u64>().ok());
            let expires = if let Some(seconds) = max_age {
                Some(
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .ok()?
                        .as_secs()
                        .saturating_add(seconds),
                )
            } else {
                attributes
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case("expires"))
                    .and_then(|(_, value)| {
                        time::OffsetDateTime::parse(
                            value,
                            &time::format_description::well_known::Rfc2822,
                        )
                        .ok()
                    })
                    .and_then(|date| date.unix_timestamp().try_into().ok())
            };
            let cookie = ScopedCookie {
                name: key.to_owned(),
                value: content.to_owned(),
                domain: format!(".{}", cookie_domain.to_ascii_lowercase()),
                path: path.into(),
                secure: raw_attributes
                    .iter()
                    .any(|attribute| attribute.eq_ignore_ascii_case("secure")),
                expires,
            };
            cookie.applies_to(origin).then_some(cookie)
        })
}
fn domain(host: &str, base: &str) -> bool {
    host == base || host.ends_with(&format!(".{base}"))
}
fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}
fn api_url(base: &str, pairs: &[(&str, &str)]) -> Result<Url> {
    let mut url = Url::parse(base)?;
    url.query_pairs_mut().extend_pairs(pairs.iter().copied());
    Ok(url)
}
fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}
fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
        .filter(|value| value.is_finite() && *value >= 0.0)
}
fn uint(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
}
fn id_from_path(url: &Url) -> String {
    url.path_segments()
        .and_then(|mut parts| parts.rfind(|part| !part.is_empty()))
        .unwrap_or_default()
        .to_owned()
}
fn source_headers(origin: &Url) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("Accept".into(), "*/*".into()),
        ("User-Agent".into(), UA.into()),
        (
            "Referer".into(),
            format!("{}/", origin.origin().ascii_serialization()),
        ),
    ])
}
fn protocol(value: &str, mime: &str) -> Protocol {
    let mime = mime.to_ascii_lowercase();
    let path = Url::parse(value)
        .ok()
        .map(|u| u.path().to_ascii_lowercase())
        .unwrap_or_default();
    if path.ends_with(".m3u8") || mime.contains("mpegurl") {
        Protocol::Hls
    } else if path.ends_with(".mpd") || mime.contains("dash+xml") {
        Protocol::Dash
    } else {
        Protocol::Http
    }
}
fn extension(value: &str, mime: &str, audio: bool) -> String {
    let path = Url::parse(value)
        .ok()
        .map(|u| u.path().to_owned())
        .unwrap_or_default();
    let ext = path
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if [
        "mp4", "webm", "ogv", "m4a", "mp3", "ogg", "opus", "flac", "aac", "wav", "mov", "m4v", "3gp",
    ]
    .contains(&ext.as_str())
    {
        ext
    } else if mime.contains("webm") {
        "webm".into()
    } else if mime.contains("mpeg") && !mime.contains("mpegurl") {
        if audio { "mp3".into() } else { "mp4".into() }
    } else if audio {
        "m4a".into()
    } else {
        "mp4".into()
    }
}
fn format(origin: &Url, id: &str, value: &str, mime: &str, audio: bool) -> Result<Format> {
    ensure!(
        !value.trim().is_empty(),
        "Сервис вернул пустую ссылку медиапотока"
    );
    let url = crate::validate_url(
        origin
            .join(value)
            .map_err(|_| anyhow!("Сервис вернул неверную ссылку медиапотока"))?
            .as_str(),
    )?;
    Ok(Format {
        id: id.into(),
        protocol: protocol(url.as_str(), mime),
        ext: extension(url.as_str(), mime, audio),
        url: url.to_string(),
        headers: source_headers(origin),
        video_codec: if audio { None } else { Some("unknown".into()) },
        audio_codec: Some("unknown".into()),
        ..Default::default()
    })
}
fn finish(mut media: Media) -> Result<Media> {
    ensure!(
        media.entries.len() <= ENTRY_LIMIT,
        "Список превышает 10000 элементов"
    );
    let mut seen = HashSet::new();
    media.formats.retain(|f| seen.insert(f.url.clone()));
    ensure!(
        !media.formats.is_empty() || !media.entries.is_empty(),
        "Сервис не вернул доступных медиапотоков или элементов списка"
    );
    if media.title.is_empty() {
        media.title = media.id.clone()
    };
    Ok(media)
}
fn base_media(url: &Url) -> Media {
    Media {
        id: id_from_path(url),
        url: url.to_string(),
        title: id_from_path(url),
        ..Default::default()
    }
}
fn is_media_type(value: &str) -> bool {
    value.starts_with("video/")
        || value.starts_with("audio/")
        || value.contains("mpegurl")
        || value.contains("dash+xml")
}
fn direct_extension(url: &Url) -> bool {
    url.path().rsplit('.').next().is_some_and(|extension| {
        [
            "mp4", "m4v", "webm", "m4a", "mp3", "ogg", "opus", "flac", "aac", "wav", "mov", "3gp",
            "m3u8", "mpd",
        ]
        .contains(&extension.to_ascii_lowercase().as_str())
    })
}
fn media_signature(bytes: &[u8]) -> bool {
    bytes.get(4..8) == Some(b"ftyp")
        || bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3])
        || bytes.starts_with(b"OggS")
        || bytes.starts_with(b"fLaC")
        || (bytes.starts_with(b"RIFF") && matches!(bytes.get(8..12), Some(b"WAVE" | b"AVI ")))
        || bytes.starts_with(b"ID3")
        || (bytes.first() == Some(&0xff)
            && bytes
                .get(1)
                .is_some_and(|value| value & 0xe0 == 0xe0 && *value != 0xff))
        || String::from_utf8_lossy(bytes)
            .trim_start_matches('\u{feff}')
            .starts_with("#EXTM3U")
        || String::from_utf8_lossy(bytes).contains("<MPD")
}
fn direct_media(url: &Url, mime: &str, size: Option<u64>) -> Media {
    let extension = url
        .path()
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mime = mime.to_ascii_lowercase();
    let audio = (mime.starts_with("audio/") && !mime.contains("mpegurl"))
        || ["mp3", "m4a", "ogg", "opus", "flac", "aac", "wav"].contains(&extension.as_str());
    let mut media = base_media(url);
    media.kind = if audio {
        MediaKind::Audio
    } else {
        MediaKind::Video
    };
    let mut stream =
        format(url, "source", url.as_str(), &mime, audio).expect("already validated HTTP URL");
    stream.headers.insert("User-Agent".into(), APP_UA.into());
    if stream.protocol == crate::Protocol::Http {
        stream.size = size;
    }
    media.formats.push(stream);
    media
}
fn objects(value: &Value, depth: u8, visit: &mut impl FnMut(&Map<String, Value>)) {
    if depth >= 64 {
        return;
    }
    match value {
        Value::Object(map) => {
            visit(map);
            for value in map.values() {
                objects(value, depth + 1, visit)
            }
        }
        Value::Array(list) => {
            for value in list {
                objects(value, depth + 1, visit)
            }
        }
        _ => {}
    }
}
fn script_json(html: &str, id: &str) -> Option<Value> {
    // HTML serialization escapes signed URL ampersands; read the script's raw text.
    let document = Html::parse_document(html);
    let selector = Selector::parse("script").ok()?;
    for script in document.select(&selector) {
        if script.value().attr("id") == Some(id) {
            return serde_json::from_str(&script.text().collect::<String>()).ok();
        }
    }
    None
}
fn json_after(html: &str, marker: &str) -> Option<Value> {
    let tail = &html[html.find(marker)? + marker.len()..];
    let start = tail.find(['{', '['])?;
    serde_json::Deserializer::from_str(&tail[start..])
        .into_iter::<Value>()
        .next()?
        .ok()
}
fn capture(value: &str, pattern: &str) -> Option<String> {
    Regex::new(pattern)
        .ok()?
        .captures(value)?
        .get(1)
        .map(|m| m.as_str().to_owned())
}
fn html_text(value: &str) -> String {
    Html::parse_fragment(value)
        .root_element()
        .text()
        .collect::<Vec<_>>()
        .join("")
}

impl Catalog {
    async fn vimeo(&self, url: &Url, _auth: &Auth) -> Result<Media> {
        let parts: Vec<_> = url.path_segments().into_iter().flatten().collect();
        ensure!(
            !parts
                .iter()
                .any(|part| ["showcase", "album", "channels", "groups"].contains(part)),
            "Vimeo: для коллекций нужен отдельный доступный список; поддерживается ссылка отдельного видео"
        );
        let id = parts
            .iter()
            .find(|part| part.chars().all(|c| c.is_ascii_digit()) && !part.is_empty())
            .ok_or_else(|| anyhow!("Vimeo: в ссылке нет идентификатора видео"))?;
        let mut endpoint = Url::parse(&format!("https://player.vimeo.com/video/{id}/config"))?;
        if let Some(hash) = url
            .query_pairs()
            .find(|(key, _)| key == "h")
            .map(|(_, value)| value.into_owned())
            .or_else(|| {
                parts
                    .iter()
                    .position(|part| part == id)
                    .and_then(|index| parts.get(index + 1))
                    .filter(|value| !value.is_empty())
                    .map(|value| value.to_string())
            })
        {
            endpoint.query_pairs_mut().append_pair("h", &hash);
        }
        let data = self.get_json(endpoint).await?;
        let mut media = parse_vimeo(url, &data)?;
        let mut reachable = Vec::new();
        for mut stream in media.formats.drain(..) {
            if stream.protocol == Protocol::Http {
                reachable.push(stream);
                continue;
            }
            let kind = if stream.protocol == Protocol::Hls {
                "hls"
            } else {
                "dash"
            };
            let mut candidates = vec![stream.url.clone()];
            if let Some(cdns) = data["request"]["files"][kind]["cdns"].as_object() {
                for cdn in cdns.values() {
                    if let Some(address) = cdn["url"].as_str()
                        && !candidates.iter().any(|value| value == address)
                    {
                        candidates.push(address.to_owned())
                    }
                }
            }
            for address in candidates {
                let mut target = crate::validate_url(&address)?;
                let mut valid = false;
                for _ in 0..4 {
                    let mut request = self
                        .http
                        .get(target.clone())
                        .timeout(Duration::from_secs(8));
                    for (name, value) in &stream.headers {
                        request = request.header(name, value);
                    }
                    let Ok(response) = request.send().await else {
                        break;
                    };
                    if response.status().is_redirection() {
                        let Some(next) = response
                            .headers()
                            .get(reqwest::header::LOCATION)
                            .and_then(|value| value.to_str().ok())
                            .and_then(|value| target.join(value).ok())
                        else {
                            break;
                        };
                        target = crate::validate_url(next.as_str())?;
                        continue;
                    }
                    if !response.status().is_success() {
                        break;
                    }
                    let Ok(manifest) = body(response).await else {
                        break;
                    };
                    valid = if kind == "hls" {
                        manifest
                            .trim_start_matches('\u{feff}')
                            .starts_with("#EXTM3U")
                    } else {
                        manifest.contains("<MPD")
                    };
                    break;
                }
                if valid {
                    stream.url = target.to_string();
                    reachable.push(stream);
                    break;
                }
            }
        }
        media.formats = reachable;
        finish(media)
    }
    async fn dailymotion(&self, url: &Url, _auth: &Auth) -> Result<Media> {
        let parts: Vec<_> = url
            .path_segments()
            .into_iter()
            .flatten()
            .filter(|p| !p.is_empty())
            .collect();
        let video = parts.first().copied() == Some("video")
            || parts.get(1).copied() == Some("video")
            || url.host_str() == Some("dai.ly");
        if video {
            let id = id_from_path(url)
                .split('_')
                .next()
                .unwrap_or_default()
                .to_owned();
            ensure!(
                id.chars().all(|ch| ch.is_ascii_alphanumeric()),
                "Dailymotion: неверный идентификатор видео"
            );
            return parse_dailymotion(
                url,
                &self
                    .get_json(Url::parse(&format!(
                        "https://www.dailymotion.com/player/metadata/video/{id}"
                    ))?)
                    .await?,
            );
        }
        let (kind, id) = if parts.first().copied() == Some("playlist") {
            ("playlist", parts.get(1).copied().unwrap_or_default())
        } else {
            ("user", parts.first().copied().unwrap_or_default())
        };
        ensure!(
            !id.is_empty()
                && id
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'),
            "Dailymotion: неверная ссылка списка"
        );
        let mut media = base_media(url);
        media.kind = if kind == "playlist" {
            MediaKind::Playlist
        } else {
            MediaKind::Channel
        };
        for page in 1..=101 {
            let data = self
                .get_json(api_url(
                    &format!("https://api.dailymotion.com/{kind}/{id}/videos"),
                    &[
                        ("fields", "id,title,duration,thumbnail_url"),
                        ("limit", "100"),
                        ("page", &page.to_string()),
                    ],
                )?)
                .await?;
            ensure!(
                data.get("error").is_none(),
                "Dailymotion: список недоступен"
            );
            let entries = data["list"]
                .as_array()
                .ok_or_else(|| anyhow!("Dailymotion изменил формат списка"))?;
            for entry in entries {
                let id = text(entry, "id");
                if !id.is_empty() {
                    media.entries.push(Entry {
                        id: id.clone(),
                        url: format!("https://www.dailymotion.com/video/{id}"),
                        title: text(entry, "title"),
                        duration: number(&entry["duration"]),
                        thumbnail: text(entry, "thumbnail_url"),
                    });
                }
            }
            ensure!(
                media.entries.len() <= ENTRY_LIMIT,
                "Dailymotion: список превышает 10000 элементов"
            );
            if data["has_more"].as_bool() != Some(true) {
                return finish(media);
            }
            ensure!(
                !entries.is_empty(),
                "Dailymotion: пустая страница с продолжением списка"
            );
        }
        bail!("Dailymotion: список не выгружен полностью после 100 страниц")
    }
    async fn bilibili(&self, url: &Url, auth: &Auth) -> Result<Media> {
        let mut source = url.clone();
        if source.host_str() == Some("b23.tv") {
            source = self.source_get(&source, url, auth).await?.url().clone();
            ensure!(
                domain(source.host_str().unwrap_or_default(), "bilibili.com"),
                "BiliBili: короткая ссылка ведёт на другой сервис"
            );
        }
        if source.path().contains("/bangumi/") {
            return self.bilibili_bangumi(&source).await;
        }
        let id = capture(source.path(), r"/(BV[A-Za-z0-9]+|av[0-9]+)").ok_or_else(|| {
            anyhow!("BiliBili: поддерживается отдельное видео или bangumi episode")
        })?;
        let id_key = if id.starts_with("BV") { "bvid" } else { "aid" };
        let id_value = if id_key == "aid" { &id[2..] } else { &id };
        let view = self
            .get_json(api_url(
                "https://api.bilibili.com/x/web-interface/view",
                &[(id_key, id_value)],
            )?)
            .await?;
        ensure!(
            view["code"].as_i64() == Some(0),
            "BiliBili: видео недоступно"
        );
        let data = &view["data"];
        let requested = source
            .query_pairs()
            .find(|(key, _)| key == "p")
            .and_then(|(_, value)| value.parse::<usize>().ok());
        let pages = data["pages"]
            .as_array()
            .ok_or_else(|| anyhow!("BiliBili изменил список частей видео"))?;
        if pages.len() > 1 && requested.is_none() {
            let mut media = bilibili_metadata(&source, data);
            media.kind = MediaKind::Playlist;
            ensure!(
                pages.len() <= ENTRY_LIMIT,
                "BiliBili: слишком много частей видео"
            );
            for page in pages {
                let index = uint(&page["page"]).unwrap_or(1);
                media.entries.push(Entry {
                    id: format!("{id}:p{index}"),
                    url: format!("https://www.bilibili.com/video/{id}?p={index}"),
                    title: text(page, "part"),
                    duration: number(&page["duration"]),
                    thumbnail: text(data, "pic"),
                });
            }
            return finish(media);
        }
        let index = requested.unwrap_or(1);
        ensure!(
            index > 0 && index <= pages.len(),
            "BiliBili: такой части видео нет"
        );
        let cid = uint(&pages[index - 1]["cid"])
            .ok_or_else(|| anyhow!("BiliBili: отсутствует cid"))?
            .to_string();
        let mut play = self
            .get_json(api_url(
                "https://api.bilibili.com/x/player/playurl",
                &[
                    (id_key, id_value),
                    ("cid", &cid),
                    ("qn", "127"),
                    ("fnval", "4048"),
                    ("fourk", "1"),
                ],
            )?)
            .await?;
        self.bilibili_delivery(&mut play, &source).await?;
        let mut media = parse_bilibili(&source, data, &play)?;
        if let Ok(subtitles) = self
            .get_json(api_url(
                "https://api.bilibili.com/x/player/v2",
                &[(id_key, id_value), ("cid", &cid)],
            )?)
            .await
            && let Some(list) = subtitles
                .pointer("/data/subtitle/subtitles")
                .and_then(Value::as_array)
        {
            for subtitle in list {
                let value = text(subtitle, "subtitle_url");
                if !value.is_empty() {
                    media.subtitles.push(Subtitle {
                        language: text(subtitle, "lan"),
                        title: text(subtitle, "lan_doc"),
                        url: media_address(&source, &value)?,
                        ext: "json".into(),
                        automatic: text(subtitle, "lan").starts_with("ai-"),
                        translatable: false,
                    });
                }
            }
        }
        Ok(media)
    }
    async fn bilibili_bangumi(&self, url: &Url) -> Result<Media> {
        let id = capture(url.path(), r"/(?:ep|ss)([0-9]+)")
            .ok_or_else(|| anyhow!("BiliBili: неверный episode/season"))?;
        let episode = url.path().contains("/ep");
        let key = if episode { "ep_id" } else { "season_id" };
        let data = self
            .get_json(api_url(
                "https://api.bilibili.com/pgc/view/web/season",
                &[(key, &id)],
            )?)
            .await?;
        ensure!(
            data["code"].as_i64() == Some(0),
            "BiliBili: сезон недоступен"
        );
        let episodes = data
            .pointer("/result/episodes")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("BiliBili: нет списка эпизодов"))?;
        if !episode {
            let mut media = base_media(url);
            media.title = text(&data["result"], "title");
            media.thumbnail = text(&data["result"], "cover");
            media.kind = MediaKind::Playlist;
            for entry in episodes {
                let id = uint(&entry["id"]).unwrap_or_default().to_string();
                media.entries.push(Entry {
                    id: id.clone(),
                    url: format!("https://www.bilibili.com/bangumi/play/ep{id}"),
                    title: format!("{} {}", text(entry, "title"), text(entry, "long_title")),
                    duration: number(&entry["duration"]).map(|v| v / 1000.),
                    thumbnail: text(entry, "cover"),
                });
            }
            return finish(media);
        }
        let entry = episodes
            .iter()
            .find(|entry| uint(&entry["id"]).map(|v| v.to_string()).as_deref() == Some(id.as_str()))
            .ok_or_else(|| anyhow!("BiliBili: эпизод не найден"))?;
        let mut play = self
            .get_json(api_url(
                "https://api.bilibili.com/pgc/player/web/playurl",
                &[
                    ("ep_id", &id),
                    ("fnval", "4048"),
                    ("qn", "127"),
                    ("fourk", "1"),
                ],
            )?)
            .await?;
        let metadata = json!({"bvid":text(entry,"bvid"),"title":format!("{} {}",text(entry,"title"),text(entry,"long_title")),"pic":text(entry,"cover"),"duration":number(&entry["duration"]).map(|v|v/1000.),"desc":text(&data["result"],"evaluate")});
        self.bilibili_delivery(&mut play, url).await?;
        parse_bilibili(url, &metadata, &play)
    }
}

fn parse_vimeo(origin: &Url, data: &Value) -> Result<Media> {
    let mut media = base_media(origin);
    let video = &data["video"];
    media.id = uint(&video["id"])
        .map(|v| v.to_string())
        .unwrap_or_else(|| id_from_path(origin));
    media.title = text(video, "title");
    media.duration = number(&video["duration"]);
    media.thumbnail = video["thumbs"]
        .as_object()
        .and_then(|m| {
            m.get("1280")
                .or_else(|| m.get("960"))
                .or_else(|| m.values().next())
        })
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    media.channel_title = text(&video["owner"], "name");
    if let Some(list) = data
        .pointer("/request/files/progressive")
        .and_then(Value::as_array)
    {
        for (index, item) in list.iter().enumerate() {
            let mut f = format(
                origin,
                &format!("http-{index}"),
                &text(item, "url"),
                "video/mp4",
                false,
            )?;
            f.width = uint(&item["width"]).map(|v| v as u32);
            f.height = uint(&item["height"]).map(|v| v as u32);
            f.fps = number(&item["fps"]);
            media.formats.push(f);
        }
    }
    for (kind, mime) in [
        ("hls", "application/vnd.apple.mpegurl"),
        ("dash", "application/dash+xml"),
    ] {
        let entry = &data["request"]["files"][kind];
        let cdn = text(entry, "default_cdn");
        let value = entry["cdns"]
            .get(&cdn)
            .or_else(|| entry["cdns"].as_object().and_then(|m| m.values().next()))
            .and_then(|v| v.get("url"))
            .and_then(Value::as_str);
        if let Some(value) = value {
            media
                .formats
                .push(format(origin, kind, value, mime, false)?);
        }
    }
    if let Some(list) = data
        .pointer("/request/text_tracks")
        .and_then(Value::as_array)
    {
        for subtitle in list {
            media.subtitles.push(Subtitle {
                language: text(subtitle, "lang"),
                title: text(subtitle, "label"),
                url: media_address(origin, &text(subtitle, "url"))?,
                ext: "vtt".into(),
                automatic: false,
                translatable: false,
            });
        }
    }
    finish(media)
}
fn parse_dailymotion(origin: &Url, data: &Value) -> Result<Media> {
    ensure!(data.get("error").is_none(), "Dailymotion: видео недоступно");
    let mut media = base_media(origin);
    media.id = text(data, "id");
    media.title = text(data, "title");
    media.description = text(data, "description");
    media.duration = number(&data["duration"]);
    media.channel_title = text(&data["owner"], "screenname");
    media.thumbnail = data["thumbnails"]
        .as_object()
        .and_then(|m| m.get("720").or_else(|| m.values().next()))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if let Some(qualities) = data["qualities"].as_object() {
        for (quality, list) in qualities {
            if let Some(list) = list.as_array() {
                for (index, item) in list.iter().enumerate() {
                    let value = text(item, "url");
                    if value.is_empty() {
                        continue;
                    }
                    let mut f = format(
                        origin,
                        &format!("{quality}-{index}"),
                        &value,
                        &text(item, "type"),
                        false,
                    )?;
                    f.height = quality.parse().ok();
                    media.formats.push(f);
                }
            }
        }
    }
    if let Some(list) = data.pointer("/subtitles/data").and_then(Value::as_object) {
        for (language, item) in list {
            if let Some(url) = item["urls"]
                .as_array()
                .and_then(|list| list.first())
                .and_then(Value::as_str)
            {
                media.subtitles.push(Subtitle {
                    language: language.clone(),
                    title: text(item, "label"),
                    url: media_address(origin, url)?,
                    ext: "srt".into(),
                    automatic: false,
                    translatable: false,
                });
            }
        }
    }
    finish(media)
}
fn bilibili_metadata(origin: &Url, data: &Value) -> Media {
    let mut media = base_media(origin);
    media.id = text(data, "bvid");
    media.title = text(data, "title");
    media.description = text(data, "desc");
    media.thumbnail = text(data, "pic");
    media.duration = number(&data["duration"]);
    media.channel_id = uint(&data["owner"]["mid"])
        .map(|v| v.to_string())
        .unwrap_or_default();
    media.channel_title = text(&data["owner"], "name");
    media
}
fn parse_bilibili(origin: &Url, metadata: &Value, response: &Value) -> Result<Media> {
    ensure!(
        response["code"].as_i64() == Some(0),
        "BiliBili: медиапотоки недоступны (возможны регион, Premium или вход)"
    );
    let data = response
        .get("data")
        .or_else(|| response.get("result"))
        .ok_or_else(|| anyhow!("BiliBili: отсутствуют данные потоков"))?;
    let mut media = bilibili_metadata(origin, metadata);
    for (kind, audio) in [("video", false), ("audio", true)] {
        if let Some(list) = data["dash"][kind].as_array() {
            for (index, item) in list.iter().enumerate() {
                let value = item
                    .get("baseUrl")
                    .or_else(|| item.get("base_url"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if value.is_empty() {
                    continue;
                }
                let mime = item
                    .get("mimeType")
                    .or_else(|| item.get("mime_type"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let mut f = format(
                    origin,
                    &format!("{kind}-{}-{index}", uint(&item["id"]).unwrap_or_default()),
                    value,
                    mime,
                    audio,
                )?;
                f.width = uint(&item["width"]).map(|v| v as u32);
                f.height = uint(&item["height"]).map(|v| v as u32);
                f.bitrate = uint(&item["bandwidth"]);
                f.fps = item
                    .get("frameRate")
                    .or_else(|| item.get("frame_rate"))
                    .and_then(Value::as_str)
                    .and_then(|s| {
                        if let Some((n, d)) = s.split_once('/') {
                            Some(n.parse::<f64>().ok()? / d.parse::<f64>().ok()?)
                        } else {
                            s.parse().ok()
                        }
                    });
                let codec = text(item, "codecs");
                if audio {
                    f.audio_codec = Some(codec);
                    f.video_codec = None
                } else {
                    f.video_codec = Some(codec);
                    f.audio_codec = None
                }
                media.formats.push(f);
            }
        }
    }
    if let Some(list) = data["durl"].as_array() {
        ensure!(
            list.len() <= 1,
            "BiliBili вернул несколько последовательных сегментов; требуется отдельная сборка segmented FLV"
        );
        for item in list {
            let mut f = format(
                origin,
                "progressive",
                &text(item, "url"),
                "video/mp4",
                false,
            )?;
            f.size = uint(&item["size"]);
            media.formats.push(f);
        }
    }
    for stream in &mut media.formats {
        stream
            .headers
            .insert("User-Agent".into(), "VideoDock/0.2".into());
        // The CDN rejects full GETs without Range even when its byte probes succeed.
        stream.headers.insert("Range".into(), "bytes=0-".into());
    }
    finish(media)
}

impl Catalog {
    async fn soundcloud(&self, url: &Url, auth: &Auth) -> Result<Media> {
        let page = body(self.source_get(url, url, auth).await?).await?;
        let hydration = json_after(&page, "window.__sc_hydration")
            .ok_or_else(|| anyhow!("SoundCloud изменил hydration документ"))?;
        let mut client_id = hydration
            .as_array()
            .into_iter()
            .flatten()
            .find(|entry| entry["hydratable"] == "apiClient")
            .map(|entry| text(&entry["data"], "id"))
            .unwrap_or_default();
        let expiring = hydration
            .as_array()
            .into_iter()
            .flatten()
            .find(|entry| entry["hydratable"] == "apiClient")
            .and_then(|entry| entry["data"]["isExpiring"].as_bool())
            .unwrap_or(false);
        if client_id.is_empty() || expiring {
            let scripts = {
                let document = Html::parse_document(&page);
                let selector = Selector::parse("script[src]").unwrap();
                document
                    .select(&selector)
                    .filter_map(|script| script.value().attr("src"))
                    .filter_map(|src| url.join(src).ok())
                    .filter(|src| domain(src.host_str().unwrap_or_default(), "sndcdn.com"))
                    .collect::<Vec<_>>()
            };
            for script in scripts.iter().take(8) {
                let script_text = body(
                    self.source_get(
                        script,
                        &Url::parse("https://soundcloud.com/")?,
                        &Auth::default(),
                    )
                    .await?,
                )
                .await?;
                if let Some(value) =
                    capture(&script_text, r#"client_id\s*:\s*["']([A-Za-z0-9]{32})["']"#)
                {
                    client_id = value;
                    break;
                }
            }
        }
        ensure!(
            !client_id.is_empty(),
            "SoundCloud: публичный идентификатор текущего клиента не найден"
        );
        let data = self
            .get_json(api_url(
                "https://api-v2.soundcloud.com/resolve",
                &[("url", url.as_str()), ("client_id", &client_id)],
            )?)
            .await?;
        match data["kind"].as_str() {
            Some("track") => self.soundcloud_track(url, &data, &client_id).await,
            Some("playlist") => {
                let mut media = soundcloud_metadata(url, &data);
                media.kind = MediaKind::Playlist;
                let list = data["tracks"]
                    .as_array()
                    .ok_or_else(|| anyhow!("SoundCloud: нет списка дорожек"))?;
                ensure!(
                    list.len() <= ENTRY_LIMIT,
                    "SoundCloud: плейлист превышает 10000 дорожек"
                );
                for batch in list.chunks(50) {
                    if batch.iter().all(|entry| entry["permalink_url"].is_string()) {
                        media.entries.extend(batch.iter().map(soundcloud_entry));
                    } else {
                        let ids = batch
                            .iter()
                            .filter_map(|entry| uint(&entry["id"]))
                            .map(|id| id.to_string())
                            .collect::<Vec<_>>()
                            .join(",");
                        let tracks = self
                            .get_json(api_url(
                                "https://api-v2.soundcloud.com/tracks",
                                &[("ids", &ids), ("client_id", &client_id)],
                            )?)
                            .await?;
                        let tracks = tracks.as_array().ok_or_else(|| {
                            anyhow!("SoundCloud: не удалось разрешить дорожки плейлиста")
                        })?;
                        ensure!(
                            tracks.len() == batch.len(),
                            "SoundCloud: часть дорожек плейлиста недоступна"
                        );
                        media.entries.extend(tracks.iter().map(soundcloud_entry));
                    }
                }
                finish(media)
            }
            Some("user") => {
                let id = uint(&data["id"])
                    .ok_or_else(|| anyhow!("SoundCloud: нет идентификатора автора"))?
                    .to_string();
                let mut media = soundcloud_metadata(url, &data);
                media.kind = MediaKind::Channel;
                media.title = text(&data, "username");
                let mut next = Some(api_url(
                    &format!("https://api-v2.soundcloud.com/users/{id}/tracks"),
                    &[
                        ("client_id", &client_id),
                        ("limit", "200"),
                        ("linked_partitioning", "1"),
                    ],
                )?);
                let mut seen = HashSet::new();
                while let Some(endpoint) = next.take() {
                    ensure!(
                        seen.insert(endpoint.as_str().to_owned()),
                        "SoundCloud повторил страницу"
                    );
                    ensure!(
                        endpoint.host_str() == Some("api-v2.soundcloud.com"),
                        "SoundCloud: продолжение ведёт на неизвестный API"
                    );
                    let page = self.get_json(endpoint).await?;
                    let tracks = page["collection"]
                        .as_array()
                        .ok_or_else(|| anyhow!("SoundCloud изменил формат списка"))?;
                    media.entries.extend(tracks.iter().map(soundcloud_entry));
                    ensure!(
                        media.entries.len() <= ENTRY_LIMIT,
                        "SoundCloud: канал превышает 10000 дорожек"
                    );
                    next = page["next_href"].as_str().map(Url::parse).transpose()?;
                    if let Some(endpoint) = next.as_mut()
                        && !endpoint.query_pairs().any(|(key, _)| key == "client_id")
                    {
                        endpoint
                            .query_pairs_mut()
                            .append_pair("client_id", &client_id);
                    }
                }
                finish(media)
            }
            _ => bail!("SoundCloud: этот тип ссылки не поддерживается"),
        }
    }
    async fn soundcloud_track(&self, url: &Url, data: &Value, client_id: &str) -> Result<Media> {
        ensure!(
            data["policy"]
                .as_str()
                .is_none_or(|policy| matches!(policy, "ALLOW" | "MONETIZE")),
            "SoundCloud: полная дорожка недоступна без дополнительного доступа"
        );
        let mut media = soundcloud_metadata(url, data);
        media.kind = MediaKind::Audio;
        let list = data
            .pointer("/media/transcodings")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("SoundCloud: нет доступных транскодирований"))?;
        for (index, transcode) in list.iter().enumerate() {
            let mut endpoint = crate::validate_url(&text(transcode, "url"))?;
            ensure!(
                domain(endpoint.host_str().unwrap_or_default(), "soundcloud.com"),
                "SoundCloud: неизвестный API транскодирования"
            );
            endpoint
                .query_pairs_mut()
                .append_pair("client_id", client_id);
            let authorization = text(data, "track_authorization");
            if !authorization.is_empty() {
                endpoint
                    .query_pairs_mut()
                    .append_pair("track_authorization", &authorization);
            }
            let Ok(resolved) = self.get_json(endpoint).await else {
                continue;
            };
            let value = text(&resolved, "url");
            if value.is_empty() {
                continue;
            }
            let mime = text(&transcode["format"], "mime_type");
            let mut stream = format(url, &format!("audio-{index}"), &value, &mime, true)?;
            if transcode["format"]["protocol"] == "hls" {
                stream.protocol = Protocol::Hls
            };
            media.formats.push(stream);
        }
        finish(media)
    }
    async fn twitch_gql(&self, client_id: &str, query: &str, variables: Value) -> Result<Value> {
        let response = self
            .http
            .post("https://gql.twitch.tv/gql")
            .header("Client-ID", client_id)
            .json(&json!({"query":query,"variables":variables}))
            .send()
            .await
            .map_err(|_| anyhow!("Twitch: не удалось выполнить запрос"))?;
        let data = json_response(response).await?;
        twitch_data(&data)
    }
    async fn twitch(&self, url: &Url) -> Result<Media> {
        let page = body(
            self.source_get(
                &Url::parse("https://www.twitch.tv/")?,
                url,
                &Auth::default(),
            )
            .await?,
        )
        .await?;
        let client_id = capture(&page, r#"clientId["']?\s*[:=]\s*["']([A-Za-z0-9]+)["']"#)
            .ok_or_else(|| anyhow!("Twitch: не найден идентификатор текущего веб-клиента"))?;
        let parts: Vec<_> = url
            .path_segments()
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect();
        if url.host_str() == Some("clips.twitch.tv") || parts.contains(&"clip") {
            let slug = id_from_path(url);
            let data=self.twitch_gql(&client_id,"query($slug:ID!){clip(slug:$slug){slug title durationSeconds thumbnailURL broadcaster{id displayName} videoQualities{frameRate quality sourceURL} playbackAccessToken(params:{platform:\"web\",playerBackend:\"mediaplayer\",playerType:\"site\"}){signature value}}}",json!({"slug":slug})).await?;
            return parse_twitch_clip(url, &data["clip"]);
        }
        if parts.first().copied() == Some("videos") {
            let id = parts.get(1).copied().unwrap_or_default();
            ensure!(
                !id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit()),
                "Twitch: неверный VOD id"
            );
            let data=self.twitch_gql(&client_id,"query($id:ID!){video(id:$id){id title lengthSeconds previewThumbnailURL owner{id displayName}} videoPlaybackAccessToken(id:$id,params:{platform:\"web\",playerBackend:\"mediaplayer\",playerType:\"site\"}){value signature}}",json!({"id":id})).await?;
            return parse_twitch_vod(url, &data);
        }
        let login = parts.first().copied().unwrap_or_default();
        ensure!(
            !login.is_empty()
                && login
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_'),
            "Twitch: нужна ссылка канала, VOD или клипа"
        );
        if parts.len() == 1 {
            let data=self.twitch_gql(&client_id,"query($login:String!){user(login:$login){id displayName stream{id title previewImageURL(width:1280,height:720)}} streamPlaybackAccessToken(channelName:$login,params:{platform:\"web\",playerBackend:\"mediaplayer\",playerType:\"site\"}){value signature}}",json!({"login":login})).await?;
            if data["user"]["stream"].is_object() {
                let mut media = base_media(url);
                media.title = text(&data["user"]["stream"], "title");
                media.thumbnail = text(&data["user"]["stream"], "previewImageURL");
                media.channel_id = text(&data["user"], "id");
                media.channel_title = text(&data["user"], "displayName");
                let token = &data["streamPlaybackAccessToken"];
                ensure!(
                    token["value"].is_string() && token["signature"].is_string(),
                    "Twitch: нет разрешения воспроизведения"
                );
                let endpoint = api_url(
                    &format!("https://usher.ttvnw.net/api/channel/hls/{login}.m3u8"),
                    &[
                        ("token", &text(token, "value")),
                        ("sig", &text(token, "signature")),
                        ("allow_source", "true"),
                        ("allow_audio_only", "true"),
                    ],
                )?;
                media.formats.push(format(
                    url,
                    "live",
                    endpoint.as_str(),
                    "application/vnd.apple.mpegurl",
                    false,
                )?);
                return finish(media);
            }
        }
        let mut media = base_media(url);
        media.kind = MediaKind::Channel;
        let mut cursor: Option<String> = None;
        let mut cursors = HashSet::new();
        loop {
            let data=self.twitch_gql(&client_id,"query($login:String!,$after:Cursor){user(login:$login){id displayName videos(first:100,after:$after){edges{cursor node{id title lengthSeconds previewThumbnailURL}} pageInfo{hasNextPage}}}}",json!({"login":login,"after":cursor})).await?;
            let user = &data["user"];
            ensure!(user.is_object(), "Twitch: канал не найден");
            media.title = text(user, "displayName");
            media.channel_title = media.title.clone();
            media.channel_id = text(user, "id");
            let edges = user["videos"]["edges"]
                .as_array()
                .ok_or_else(|| anyhow!("Twitch: список VOD недоступен"))?;
            for edge in edges {
                let item = &edge["node"];
                let id = text(item, "id");
                media.entries.push(Entry {
                    id: id.clone(),
                    url: format!("https://www.twitch.tv/videos/{id}"),
                    title: text(item, "title"),
                    duration: number(&item["lengthSeconds"]),
                    thumbnail: text(item, "previewThumbnailURL"),
                });
            }
            ensure!(
                media.entries.len() <= ENTRY_LIMIT,
                "Twitch: канал превышает 10000 VOD"
            );
            if user["videos"]["pageInfo"]["hasNextPage"] != true {
                break;
            }
            cursor = edges
                .last()
                .and_then(|edge| edge["cursor"].as_str())
                .map(str::to_owned);
            ensure!(
                cursor
                    .as_ref()
                    .is_some_and(|cursor| cursors.insert(cursor.clone())),
                "Twitch: неверное продолжение списка VOD"
            );
        }
        finish(media)
    }
}
fn soundcloud_metadata(origin: &Url, data: &Value) -> Media {
    let mut media = base_media(origin);
    media.id = uint(&data["id"])
        .map(|id| id.to_string())
        .unwrap_or_default();
    media.title = text(data, "title");
    media.description = text(data, "description");
    media.duration = number(&data["full_duration"])
        .or_else(|| number(&data["duration"]))
        .map(|v| v / 1000.);
    media.thumbnail = text(data, "artwork_url");
    media.channel_id = uint(&data["user"]["id"])
        .map(|id| id.to_string())
        .unwrap_or_default();
    media.channel_title = text(&data["user"], "username");
    media
}
fn soundcloud_entry(data: &Value) -> Entry {
    Entry {
        id: uint(&data["id"])
            .map(|id| id.to_string())
            .unwrap_or_default(),
        url: text(data, "permalink_url"),
        title: text(data, "title"),
        duration: number(&data["duration"]).map(|v| v / 1000.),
        thumbnail: text(data, "artwork_url"),
    }
}
fn parse_twitch_vod(origin: &Url, data: &Value) -> Result<Media> {
    let video = &data["video"];
    ensure!(video.is_object(), "Twitch: VOD недоступен");
    let token = &data["videoPlaybackAccessToken"];
    ensure!(
        token["value"].is_string() && token["signature"].is_string(),
        "Twitch: нет разрешения воспроизведения VOD"
    );
    let mut media = base_media(origin);
    media.id = text(video, "id");
    media.title = text(video, "title");
    media.duration = number(&video["lengthSeconds"]);
    media.thumbnail = text(video, "previewThumbnailURL");
    media.channel_id = text(&video["owner"], "id");
    media.channel_title = text(&video["owner"], "displayName");
    let url = api_url(
        &format!("https://usher.ttvnw.net/vod/{}.m3u8", media.id),
        &[
            ("nauth", &text(token, "value")),
            ("nauthsig", &text(token, "signature")),
            ("allow_source", "true"),
            ("allow_audio_only", "true"),
        ],
    )?;
    media.formats.push(format(
        origin,
        "vod",
        url.as_str(),
        "application/vnd.apple.mpegurl",
        false,
    )?);
    finish(media)
}
fn parse_twitch_clip(origin: &Url, data: &Value) -> Result<Media> {
    ensure!(data.is_object(), "Twitch: клип недоступен");
    let mut media = base_media(origin);
    media.id = text(data, "slug");
    media.title = text(data, "title");
    media.duration = number(&data["durationSeconds"]);
    media.thumbnail = text(data, "thumbnailURL");
    media.channel_id = text(&data["broadcaster"], "id");
    media.channel_title = text(&data["broadcaster"], "displayName");
    if let Some(list) = data["videoQualities"].as_array() {
        for (index, item) in list.iter().enumerate() {
            let mut url = crate::validate_url(&text(item, "sourceURL"))?;
            let token = &data["playbackAccessToken"];
            if token["value"].is_string() && token["signature"].is_string() {
                url.query_pairs_mut()
                    .append_pair("sig", &text(token, "signature"))
                    .append_pair("token", &text(token, "value"));
            }
            let mut stream = format(
                origin,
                &format!("clip-{index}"),
                url.as_str(),
                "video/mp4",
                false,
            )?;
            stream.height = item["quality"].as_str().and_then(|v| v.parse().ok());
            stream.fps = number(&item["frameRate"]);
            media.formats.push(stream);
        }
    }
    finish(media)
}

impl Catalog {
    async fn rumble(&self, url: &Url, auth: &Auth) -> Result<Media> {
        let embed = if url.path().starts_with("/embed/") {
            Some(id_from_path(url))
        } else {
            None
        };
        let id = if let Some(id) = embed {
            id
        } else {
            let page = body(self.source_get(url, url, auth).await?).await?;
            if url.path().starts_with("/c/")
                || url.path().starts_with("/user/")
                || url.path().starts_with("/channel/")
            {
                return self.rumble_channel(url, auth, &page).await;
            }
            capture(
                &page,
                r#"(?:rumble\.com/embed/|"video"\s*:\s*")([A-Za-z0-9]+)"#,
            )
            .ok_or_else(|| anyhow!("Rumble: embed id не найден; требуется доступ к странице"))?
        };
        ensure!(
            id.chars().all(|ch| ch.is_ascii_alphanumeric()),
            "Rumble: неверный embed id"
        );
        let endpoint = api_url(
            "https://rumble.com/embedJS/u3/",
            &[("request", "video"), ("ver", "2"), ("v", &id)],
        )?;
        let response = self
            .http
            .get(endpoint)
            .header("User-Agent", "VideoDock/0.2")
            .header("Referer", "https://rumble.com/")
            .send()
            .await
            .map_err(|_| anyhow!("Rumble: запрос публичного embed API не выполнен"))?;
        let mut media = parse_rumble(url, &json_response(response).await?)?;
        for format in &mut media.formats {
            format
                .headers
                .insert("User-Agent".into(), "VideoDock/0.2".into());
        }
        Ok(media)
    }
    async fn rumble_channel(&self, url: &Url, auth: &Auth, first: &str) -> Result<Media> {
        let mut media = base_media(url);
        media.kind = MediaKind::Channel;
        let mut current = url.clone();
        let mut page = first.to_owned();
        let mut seen = HashSet::new();
        let mut pages = HashSet::new();
        loop {
            ensure!(
                pages.insert(current.as_str().to_owned()),
                "Rumble повторил страницу канала"
            );
            let (entries, next) = {
                let document = Html::parse_document(&page);
                let selector = Selector::parse(
                    ".video-item a[href], .video-listing-entry a[href], article a[href]",
                )
                .unwrap();
                let mut entries = Vec::new();
                for link in document.select(&selector) {
                    if let Some(target) = link
                        .value()
                        .attr("href")
                        .and_then(|value| url.join(value).ok())
                        .filter(|value| {
                            same_origin(value, url)
                                && value.path().starts_with("/v")
                                && value.path().ends_with(".html")
                        })
                        && seen.insert(target.to_string())
                    {
                        entries.push(Entry {
                            id: id_from_path(&target),
                            url: target.to_string(),
                            title: link
                                .value()
                                .attr("title")
                                .map(str::to_owned)
                                .unwrap_or_else(|| {
                                    link.text().collect::<Vec<_>>().join(" ").trim().to_owned()
                                }),
                            ..Default::default()
                        });
                    }
                }
                let next_selector = Selector::parse(
                    "a[rel=next], .pagination a.pagination__button--next, a.paginator--next",
                )
                .unwrap();
                let next = document
                    .select(&next_selector)
                    .next()
                    .and_then(|link| link.value().attr("href"))
                    .and_then(|value| url.join(value).ok());
                (entries, next)
            };
            ensure!(
                !entries.is_empty() || next.is_none(),
                "Rumble: страница канала не содержит распознанных видео"
            );
            media.entries.extend(entries);
            ensure!(
                media.entries.len() <= ENTRY_LIMIT,
                "Rumble: канал превышает 10000 видео"
            );
            let Some(next) = next else { break };
            ensure!(
                same_origin(&next, url),
                "Rumble: продолжение ведёт на другой сайт"
            );
            current = next;
            page = body(self.source_get(&current, url, auth).await?).await?;
        }
        finish(media)
    }
    async fn bitchute(&self, url: &Url) -> Result<Media> {
        let parts: Vec<_> = url
            .path_segments()
            .into_iter()
            .flatten()
            .filter(|p| !p.is_empty())
            .collect();
        let id = parts.get(1).copied().unwrap_or_default();
        ensure!(
            !id.is_empty()
                && id
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'),
            "BitChute: неверная ссылка видео или канала"
        );
        if parts.first().copied() == Some("channel") {
            let metadata = self
                .post_json(
                    "https://api.bitchute.com/api/beta9/channel",
                    &json!({"channel_id":id}),
                )
                .await?;
            let mut media = base_media(url);
            media.kind = MediaKind::Channel;
            media.title = text(&metadata, "channel_name");
            media.channel_id = id.into();
            media.channel_title = media.title.clone();
            let mut offset = 0;
            loop {
                let response=self.post_json("https://api.bitchute.com/api/beta/channel/videos",&json!({"channel_id":id,"offset":offset,"limit":100,"order_by":"new","state_id":"published"})).await?;
                let list = response["videos"]
                    .as_array()
                    .ok_or_else(|| anyhow!("BitChute изменил список видео канала"))?;
                media.entries.extend(list.iter().map(bitchute_entry));
                offset += list.len();
                ensure!(
                    media.entries.len() <= ENTRY_LIMIT,
                    "BitChute: канал превышает 10000 видео"
                );
                if list.len() < 100 {
                    break;
                }
            }
            return finish(media);
        }
        ensure!(
            matches!(parts.first().copied(), Some("video" | "embed")),
            "BitChute: этот тип ссылки не поддерживается"
        );
        let metadata = self
            .post_json(
                "https://api.bitchute.com/api/beta9/video",
                &json!({"video_id":id}),
            )
            .await?;
        let payload = self
            .post_json(
                "https://api.bitchute.com/api/beta/video/media",
                &json!({"video_id":id}),
            )
            .await?;
        parse_bitchute(url, &metadata, &payload)
    }
    async fn niconico(&self, url: &Url, auth: &Auth) -> Result<Media> {
        let response = self.source_get(url, url, auth).await?;
        let origin = response.url().clone();
        let page = body(response).await?;
        let data = nico_metadata(&page)
            .ok_or_else(|| anyhow!("NicoVideo: текущий server-response не найден"))?;
        let mut media = parse_nico_metadata(&origin, &data);
        let id = text(&data["video"], "id");
        ensure!(
            !id.is_empty() && id.chars().all(|ch| ch.is_ascii_alphanumeric()),
            "NicoVideo: неверный идентификатор видео"
        );
        let videos = data
            .pointer("/media/contents/videos")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("NicoVideo: нет доступных видеодорожек"))?;
        let audios = data
            .pointer("/media/contents/audios")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("NicoVideo: нет доступных аудиодорожек"))?;
        let mut outputs = Vec::new();
        for video in videos.iter().filter(|item| item["isAvailable"] == true) {
            for audio in audios.iter().filter(|item| item["isAvailable"] == true) {
                outputs.push(json!([text(video, "id"), text(audio, "id")]));
            }
        }
        ensure!(
            !outputs.is_empty() && outputs.len() <= 128,
            "NicoVideo: нет разрешённых комбинаций дорожек или их слишком много"
        );
        let key = text(&data["media"], "accessRightKey");
        ensure!(
            !key.is_empty(),
            "NicoVideo: нет разрешения access-right; требуется вход или доступ к видео"
        );
        let endpoint = api_url(
            &format!("https://nvapi.nicovideo.jp/v1/watch/{id}/access-rights/hls"),
            &[("actionTrackId", &text(&data["client"], "watchTrackId"))],
        )?;
        let response = self
            .http
            .post(endpoint)
            .header("Content-Type", "application/json")
            .header("X-Request-With", "https://www.nicovideo.jp")
            .header("X-Frontend-Id", "6")
            .header("X-Frontend-Version", "0")
            .header("X-Access-Right-Key", key)
            .header("Origin", "https://www.nicovideo.jp")
            .header("Referer", "https://www.nicovideo.jp/")
            .json(&json!({"outputs":outputs}))
            .send()
            .await
            .map_err(|_| anyhow!("NicoVideo: запрос доступа к HLS не выполнен"))?;
        let session = issued_cookie(
            response.url(),
            response.headers(),
            "domand_bid",
            "nicovideo.jp",
        );
        let payload = json_response(response).await?;
        let address = payload
            .pointer("/data/contentUrl")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("NicoVideo: HLS не разрешён"))?;
        let target = crate::validate_url(address)?;
        ensure!(
            target.scheme() == "https"
                && domain(target.host_str().unwrap_or_default(), "domand.nicovideo.jp"),
            "NicoVideo: неизвестный CDN доставки"
        );
        let mut stream = format(
            &origin,
            "hls",
            target.as_str(),
            "application/vnd.apple.mpegurl",
            false,
        )?;
        if let Some(session) = session {
            stream.cookies.push(session);
        }
        media.formats.push(stream);
        finish(media)
    }
    async fn likee(&self, url: &Url, auth: &Auth) -> Result<Media> {
        let response = self.source_get(url, url, auth).await?;
        let origin = response.url().clone();
        let page = body(response).await?;
        ensure!(
            origin.path().trim_end_matches('/') != "/notfound",
            "Likee: видео не найдено"
        );
        let id = capture(origin.path(), r"/(?:video/)?([0-9]{8,})(?:/)?$");
        if let Some(id) = id {
            let response = self
                .post_json(
                    "https://api.like-video.com/likee-activity-flow-micro/videoApi/getVideoInfo",
                    &json!({"postIds":[id]}),
                )
                .await?;
            return parse_likee(&origin, &response, &page);
        }
        let generic = parse_html(&origin, &page)?;
        if !generic.formats.is_empty() {
            return finish(generic);
        }
        bail!(
            "Likee: не удалось найти ролик. Укажите прямую ссылку на видео."
        )
    }
    async fn naver(&self, url: &Url, auth: &Auth) -> Result<Media> {
        let response = self.source_get(url, url, auth).await?;
        if let Some(id) = naver_clip_id(response.url()) {
            drop(response);
            let endpoint = api_url(
                "https://api-videohub.naver.com/shortformhub/feeds/v9/card",
                &[
                    ("seedMediaId", &id),
                    ("serviceType", "NTV"),
                    ("recType", "AIRS"),
                    ("seedType", "SPECIFIC"),
                    ("mediaType", "VOD"),
                ],
            )?;
            return parse_naver_clip(url, &id, &self.get_json(endpoint).await?);
        }
        let page = body(response).await?;
        let (video_id, key) = naver_ticket(&page)
            .ok_or_else(|| anyhow!("NaverTV не предоставил данные для воспроизведения"))?;
        ensure!(
            video_id.chars().all(|ch| ch.is_ascii_alphanumeric()),
            "NaverTV: неверный video id"
        );
        let endpoint = api_url(
            &format!("https://apis.naver.com/rmcnmv/rmcnmv/vod/play/v2.0/{video_id}"),
            &[("key", &key)],
        )?;
        parse_naver(url, &self.get_json(endpoint).await?)
    }
}
fn parse_rumble(origin: &Url, data: &Value) -> Result<Media> {
    let mut media = base_media(origin);
    media.id = uint(&data["vid"])
        .map(|v| v.to_string())
        .unwrap_or_else(|| id_from_path(origin));
    media.title = text(data, "title");
    media.duration = number(&data["duration"]);
    media.thumbnail = text(data, "i");
    media.channel_title = text(&data["author"], "name");
    if let Some(types) = data["ua"].as_object() {
        for (kind, qualities) in types {
            if let Some(qualities) = qualities.as_object() {
                for (quality, item) in qualities {
                    let value = text(item, "url");
                    if value.is_empty() {
                        continue;
                    }
                    let mime = match kind.as_str() {
                        "hls" => "application/vnd.apple.mpegurl",
                        "dash" => "application/dash+xml",
                        "webm" => "video/webm",
                        _ => "video/mp4",
                    };
                    let mut stream =
                        format(origin, &format!("{kind}-{quality}"), &value, mime, false)?;
                    stream.height = uint(&item["meta"]["h"])
                        .or_else(|| quality.parse().ok())
                        .map(|v| v as u32);
                    stream.width = uint(&item["meta"]["w"]).map(|v| v as u32);
                    stream.bitrate = uint(&item["meta"]["bitrate"]);
                    stream.size = uint(&item["meta"]["size"]);
                    media.formats.push(stream);
                }
            }
        }
    }
    if let Some(captions) = data["cc"].as_array() {
        for caption in captions {
            let value = text(caption, "url");
            if !value.is_empty() {
                media.subtitles.push(Subtitle {
                    language: text(caption, "lang"),
                    title: text(caption, "name"),
                    url: media_address(origin, &value)?,
                    ext: "vtt".into(),
                    ..Default::default()
                });
            }
        }
    }
    finish(media)
}
fn bitchute_entry(data: &Value) -> Entry {
    let id = text(data, "video_id");
    Entry {
        id: id.clone(),
        url: format!("https://www.bitchute.com/video/{id}"),
        title: text(data, "video_name"),
        duration: duration(&data["duration"]),
        thumbnail: text(data, "thumbnail_url"),
    }
}
fn parse_bitchute(origin: &Url, metadata: &Value, payload: &Value) -> Result<Media> {
    let mut media = base_media(origin);
    media.id = text(metadata, "video_id");
    media.title = text(metadata, "video_name");
    media.description = text(metadata, "description");
    media.thumbnail = text(metadata, "thumbnail_url");
    media.duration = duration(&metadata["duration"]);
    media.channel_id = text(&metadata["channel"], "channel_id");
    media.channel_title = text(&metadata["channel"], "channel_name");
    let address = text(payload, "media_url");
    ensure!(!address.is_empty(), "BitChute: медиапоток недоступен");
    media.formats.push(format(
        origin,
        "source",
        &address,
        &text(payload, "media_type"),
        false,
    )?);
    finish(media)
}
fn nico_metadata(html: &str) -> Option<Value> {
    let document = Html::parse_document(html);
    let selector = Selector::parse("meta[name=server-response]").ok()?;
    let content = document.select(&selector).next()?.value().attr("content")?;
    let root: Value = serde_json::from_str(content).ok()?;
    root.pointer("/data/response/$watchV4/data")
        .or_else(|| root.pointer("/data/response"))
        .cloned()
}
fn parse_nico_metadata(origin: &Url, data: &Value) -> Media {
    let mut media = base_media(origin);
    media.id = text(&data["video"], "id");
    media.title = text(&data["video"], "title");
    media.description = html_text(&text(&data["video"], "description"));
    media.duration = number(&data["video"]["duration"]);
    media.thumbnail = text(&data["video"]["thumbnail"], "player");
    if media.thumbnail.is_empty() {
        media.thumbnail = text(&data["video"]["thumbnail"], "url")
    };
    media
}
fn parse_likee(origin: &Url, data: &Value, html: &str) -> Result<Media> {
    ensure!(
        data["code"].as_i64().is_none_or(|code| code == 0),
        "Likee: видео недоступно или изменился API"
    );
    let mut media = base_media(origin);
    let mut found = None;
    objects(&data["data"], 0, &mut |object| {
        if found.is_none() && object.get("videoUrl").and_then(Value::as_str).is_some() {
            found = Some(Value::Object(object.clone()));
        }
    });
    let item = found.ok_or_else(|| anyhow!("Likee: нет публичного videoUrl"))?;
    media.id = text(&item, "postId");
    media.title = text(&item, "msg");
    if media.title.is_empty() {
        media.title = meta(html, "og:title").unwrap_or_default()
    };
    media.thumbnail = text(&item, "coverUrl");
    media.duration =
        number(&item["duration"]).or_else(|| number(&item["videoTime"]).map(|value| value / 1000.));
    media.formats.push(format(
        origin,
        "source",
        &text(&item, "videoUrl"),
        "video/mp4",
        false,
    )?);
    finish(media)
}
fn naver_clip_id(url: &Url) -> Option<String> {
    if url.host_str() != Some("m.naver.com")
        || !matches!(
            url.path().trim_end_matches('/'),
            "/shorts" | "/shorts/oembed"
        )
        || !url
            .query_pairs()
            .any(|(k, v)| k == "serviceType" && v == "NTV")
    {
        return None;
    }
    url.query_pairs().find_map(|(k, v)| {
        (k == "seedMediaId" && v.len() == 36 && v.bytes().all(|c| c.is_ascii_hexdigit()))
            .then(|| v.into_owned())
    })
}

fn parse_naver_clip(origin: &Url, id: &str, data: &Value) -> Result<Media> {
    let clip = &data["card"]["content"];
    ensure!(
        clip["mediaId"] == id && clip["serviceType"] == "NTV",
        "NaverTV вернул другой клип"
    );
    ensure!(
        clip["vod"]["playable"] == true && clip.get("error").is_none_or(Value::is_null),
        "NaverTV: клип недоступен"
    );
    if let Some(requested) = origin
        .path()
        .strip_prefix("/v/")
        .map(|v| v.trim_end_matches('/'))
    {
        ensure!(clip["contentId"] == requested, "NaverTV вернул другой клип");
    }
    if let Some(requested) = naver_clip_id(origin) {
        ensure!(id == requested, "NaverTV вернул другой клип");
    }
    let mpd = &clip["vod"]["playback"]["MPD"][0];
    ensure!(
        mpd["@nvod:videoId"] == id
            && mpd["@type"] == "static"
            && mpd.get("ContentProtection").is_none()
            && mpd["Period"][0].get("ContentProtection").is_none()
            && mpd["Period"].as_array().is_some_and(|v| v.len() == 1),
        "NaverTV: неподдерживаемый формат клипа"
    );
    let mut media = base_media(origin);
    media.id = id.into();
    media.title = text(clip, "title");
    media.duration = duration(&mpd["@mediaPresentationDuration"]);
    for set in mpd["Period"][0]["AdaptationSet"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if set["@mimeType"] != "video/mp4" || set.get("ContentProtection").is_some() {
            continue;
        }
        for item in set["Representation"].as_array().into_iter().flatten() {
            if item.get("ContentProtection").is_some() || item.get("SegmentTemplate").is_some() {
                continue;
            }
            let Some(url) = item["BaseURL"][0].as_str() else {
                continue;
            };
            let Some((video, audio)) = item["@codecs"].as_str().and_then(|c| c.split_once(','))
            else {
                continue;
            };
            if !url.starts_with("https://") || !audio.trim().starts_with("mp4a") {
                continue;
            }
            let mut f = format(
                origin,
                &format!("clip-{}", media.formats.len()),
                url,
                "video/mp4",
                false,
            )?;
            // Use the bounded range downloader for large Clip responses on mobile networks.
            #[cfg(target_os = "android")]
            f.headers.insert("Range".into(), "bytes=0-".into());
            f.width = uint(&item["@width"]).and_then(|v| v.try_into().ok());
            f.height = uint(&item["@height"]).and_then(|v| v.try_into().ok());
            f.fps = number(&item["@frameRate"]);
            f.bitrate = uint(&item["@bandwidth"]);
            f.video_codec = Some(video.trim().into());
            f.audio_codec = Some(audio.trim().into());
            media.formats.push(f);
        }
    }
    finish(media)
}

fn naver_ticket(html: &str) -> Option<(String, String)> {
    let video_id = capture(
        html,
        r#"["'](?:videoId|vid)["']\s*:\s*["']([A-Za-z0-9]+)["']"#,
    )?;
    let key = capture(html, r#"["'](?:inKey|inkey)["']\s*:\s*["']([^"']+)["']"#)?;
    Some((video_id, key))
}
fn parse_naver(origin: &Url, data: &Value) -> Result<Media> {
    let mut media = base_media(origin);
    media.title = text(&data["meta"], "subject");
    media.thumbnail = text(&data["meta"]["cover"], "source");
    media.duration = number(&data["meta"]["duration"]);
    if let Some(list) = data.pointer("/videos/list").and_then(Value::as_array) {
        for (index, item) in list.iter().enumerate() {
            let mut stream = format(
                origin,
                &format!("http-{index}"),
                &text(item, "source"),
                "video/mp4",
                false,
            )?;
            stream.width = uint(&item["width"]).map(|v| v as u32);
            stream.height = uint(&item["height"]).map(|v| v as u32);
            stream.bitrate = number(&item["videoBitrate"]).map(|value| (value * 1000.) as u64);
            stream.size = uint(&item["size"]);
            media.duration = media.duration.or_else(|| number(&item["duration"]));
            media.formats.push(stream);
        }
    }
    if let Some(list) = data.pointer("/streams/list").and_then(Value::as_array) {
        for (index, item) in list.iter().enumerate() {
            let value = text(item, "source");
            if !value.is_empty() {
                media.formats.push(format(
                    origin,
                    &format!("hls-{index}"),
                    &value,
                    "application/vnd.apple.mpegurl",
                    false,
                )?);
            }
        }
    }
    if let Some(list) = data.pointer("/captions/list").and_then(Value::as_array) {
        for item in list {
            let value = text(item, "source");
            if !value.is_empty() {
                media.subtitles.push(Subtitle {
                    language: text(item, "locale"),
                    title: text(item, "label"),
                    url: media_address(origin, &value)?,
                    ext: if value.contains(".vtt") {
                        "vtt".into()
                    } else {
                        "ttml".into()
                    },
                    automatic: false,
                    translatable: false,
                });
            }
        }
    }
    finish(media)
}

fn parse_tiktok(origin: &Url, html: &str) -> Result<Media> {
    let wanted = capture(origin.path(), r"/video/([0-9]+)");
    let hydration = script_json(html, "__UNIVERSAL_DATA_FOR_REHYDRATION__");
    let detail = hydration
        .as_ref()
        .and_then(|root| root.pointer("/__DEFAULT_SCOPE__/webapp.video-detail"));
    if let Some(detail) = detail
        && uint(&detail["statusCode"]) == Some(10204)
        && text(detail, "statusMsg")
            .split(',')
            .any(|reason| reason.trim() == "ru_cross_border_block")
    {
        bail!("TikTok ограничил просмотр этого видео в регионе вашего подключения")
    }
    let item = detail
        .and_then(|detail| detail.pointer("/itemInfo/itemStruct"))
        .filter(|item| item.is_object())
        .cloned()
        .or_else(|| {
            let legacy = script_json(html, "SIGI_STATE")?;
            let items = legacy["ItemModule"].as_object()?;
            wanted
                .as_ref()
                .and_then(|id| items.get(id))
                .or_else(|| (items.len() == 1).then(|| items.values().next()).flatten())
                .cloned()
        })
        .ok_or_else(|| anyhow!("TikTok не предоставил данные об этом видео"))?;
    if let Some(wanted) = wanted {
        ensure!(text(&item, "id") == wanted, "TikTok вернул другое видео");
    }
    let mut media = base_media(origin);
    media.id = text(&item, "id");
    media.title = text(&item, "desc");
    media.duration = number(&item["video"]["duration"]);
    media.thumbnail = text(&item["video"], "cover");
    media.channel_id = text(&item["author"], "id");
    media.channel_title = text(&item["author"], "uniqueId");
    let video = &item["video"];
    // Selection prefers the later stream on equal quality; downloadAddr can reject downloads.
    for key in ["downloadAddr", "playAddr"] {
        if let Some(value) = video[key].as_str().filter(|v| !v.is_empty()) {
            let mut stream = format(origin, key, value, "video/mp4", false)?;
            stream.width = uint(&video["width"]).map(|v| v as u32);
            stream.height = uint(&video["height"]).map(|v| v as u32);
            stream.bitrate = uint(&video["bitrate"]);
            if key == "playAddr" && text(video, "format").eq_ignore_ascii_case("dash") {
                stream.audio_codec = None;
            }
            media.formats.push(stream);
        }
    }
    if let Some(list) = video["bitrateInfo"].as_array() {
        for (index, item) in list.iter().enumerate() {
            if let Some(value) = item
                .pointer("/PlayAddr/UrlList")
                .and_then(Value::as_array)
                .and_then(|list| list.first())
                .and_then(Value::as_str)
            {
                let mut stream = format(
                    origin,
                    &format!("bitrate-{index}"),
                    value,
                    "video/mp4",
                    false,
                )?;
                stream.bitrate = uint(&item["Bitrate"]);
                stream.size = uint(&item["PlayAddr"]["DataSize"]).filter(|size| *size > 0);
                stream.width = uint(&item["PlayAddr"]["Width"]).map(|v| v as u32);
                stream.height = uint(&item["PlayAddr"]["Height"]).map(|v| v as u32);
                if text(item, "Format").eq_ignore_ascii_case("dash") {
                    stream.audio_codec = None;
                }
                media.formats.push(stream);
            }
        }
    }
    if let Some(list) = video["bitrateAudioInfo"].as_array() {
        for (index, item) in list.iter().enumerate() {
            if let Some(value) = ["MainUrl", "BackupUrl"]
                .iter()
                .filter_map(|key| item["UrlList"][key].as_str())
                .find(|value| !value.is_empty())
            {
                let mut stream =
                    format(origin, &format!("audio-{index}"), value, "audio/mp4", true)?;
                stream.bitrate = uint(&item["Bitrate"]);
                stream.size = uint(&item["AudioDataSize"]);
                media.formats.push(stream);
            }
        }
    }
    if let Some(list) = video["subtitleInfos"].as_array() {
        for item in list {
            let value = text(item, "Url");
            if !value.is_empty() {
                media.subtitles.push(Subtitle {
                    language: text(item, "LanguageCodeName"),
                    title: text(item, "LanguageName"),
                    url: media_address(origin, &value)?,
                    ext: "vtt".into(),
                    automatic: item["Source"] == "ASR",
                    translatable: false,
                });
            }
        }
    }
    finish(media)
}
fn parse_facebook(origin: &Url, html: &str) -> Result<Media> {
    let mut media = base_media(origin);
    let wanted = origin
        .query_pairs()
        .find(|(key, _)| key == "v")
        .map(|(_, value)| value.into_owned())
        .or_else(|| capture(origin.path(), r"/(?:videos|video|reel)/([A-Za-z0-9_-]+)"));
    ensure!(
        wanted.is_some() || origin.path().contains("/share/v/"),
        "Facebook: нужна ссылка отдельного видео; выгрузка профиля не поддерживается"
    );
    if let Some(id) = &wanted {
        media.id = id.clone();
    }
    let mut structured_video = false;
    media.title = meta(html, "og:title").unwrap_or_default();
    media.thumbnail = meta(html, "og:image").unwrap_or_default();
    let document = Html::parse_document(html);
    let selector = Selector::parse("script").unwrap();
    for script in document.select(&selector) {
        if let Ok(data) = serde_json::from_str::<Value>(&script.text().collect::<String>()) {
            objects(&data, 0, &mut |object| {
                let has_video = [
                    "browser_native_hd_url",
                    "browser_native_sd_url",
                    "playable_url_quality_hd",
                    "playable_url",
                    "dash_manifest",
                ]
                .iter()
                .any(|key| object.get(*key).is_some_and(Value::is_string));
                if has_video {
                    structured_video = true;
                }
                if let Some(wanted) = &wanted
                    && let Some(id) = object
                        .get("id")
                        .or_else(|| object.get("video_id"))
                        .and_then(|value| {
                            value
                                .as_str()
                                .map(str::to_owned)
                                .or_else(|| uint(value).map(|id| id.to_string()))
                        })
                    && id != *wanted
                {
                    return;
                }
                for key in [
                    "browser_native_hd_url",
                    "browser_native_sd_url",
                    "playable_url_quality_hd",
                    "playable_url",
                ] {
                    if let Some(value) = object
                        .get(key)
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                        && let Ok(stream) = format(origin, key, value, "video/mp4", false)
                    {
                        media.formats.push(stream);
                    }
                }
                if let Some(manifest) = object.get("dash_manifest").and_then(Value::as_str) {
                    media.formats.extend(inline_dash(origin, manifest));
                }
                if has_video
                    && let Some(value) = object.get("playable_duration_in_ms").and_then(number)
                {
                    media.duration = Some(value / 1000.)
                }
            });
        }
    }
    if let Some(wanted) = &wanted
        && let Some(data) = json_after(html, r#""videoData":"#)
    {
        for item in data
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item["video_id"].as_str() == Some(wanted))
        {
            for key in ["sd_src", "hd_src"] {
                if let Some(value) = item[key].as_str().filter(|value| !value.is_empty()) {
                    let mut stream = format(origin, key, value, "video/mp4", false)?;
                    if key == "hd_src" {
                        stream.width = item["original_width"]
                            .as_u64()
                            .and_then(|value| value.try_into().ok());
                        stream.height = item["original_height"]
                            .as_u64()
                            .and_then(|value| value.try_into().ok());
                    }
                    media.formats.push(stream);
                }
            }
        }
    }
    let pattern = Regex::new(
        r#""(browser_native_hd_url|browser_native_sd_url|playable_url_quality_hd|playable_url)"\s*:\s*("(?:[^"\\]|\\.)*")"#,
    )?;
    for captures in pattern.captures_iter(html).filter(|_| !structured_video) {
        if let Ok(value) = serde_json::from_str::<String>(&captures[2])
            && !value.is_empty()
        {
            media
                .formats
                .push(format(origin, &captures[1], &value, "video/mp4", false)?);
        }
    }
    finish(media).map_err(|_|anyhow!("Facebook: страница не отдала доступные native video URLs; нужен разрешённый доступ или актуальный parser"))
}
fn inline_dash(origin: &Url, manifest: &str) -> Vec<Format> {
    let mut result = Vec::new();
    let adaptations = Regex::new(r"(?s)<AdaptationSet\b([^>]*)>(.*?)</AdaptationSet>").unwrap();
    let representations =
        Regex::new(r"(?s)<Representation\b([^>]*)>(.*?)</Representation>").unwrap();
    for adaptation in adaptations.captures_iter(manifest) {
        let audio = adaptation[1].contains("audio/");
        for representation in representations.captures_iter(&adaptation[2]) {
            let Some(value) = capture(&representation[2], r"(?s)<BaseURL[^>]*>(.*?)</BaseURL>")
            else {
                continue;
            };
            let value = html_text(&value);
            if Url::parse(&value)
                .ok()
                .is_none_or(|url| !url.path().ends_with(".mp4"))
            {
                continue;
            }
            if let Ok(mut stream) = format(
                origin,
                &format!("dash-inline-{}", result.len()),
                &value,
                if audio { "audio/mp4" } else { "video/mp4" },
                audio,
            ) {
                stream.width =
                    capture(&representation[1], r#"width="([0-9]+)""#).and_then(|v| v.parse().ok());
                stream.height = capture(&representation[1], r#"height="([0-9]+)""#)
                    .and_then(|v| v.parse().ok());
                let codec = capture(&representation[1], r#"codecs="([^"]+)""#)
                    .or_else(|| capture(&adaptation[1], r#"codecs="([^"]+)""#));
                if audio {
                    stream.audio_codec = codec;
                    stream.video_codec = None
                } else {
                    stream.video_codec = codec.or(Some("unknown".into()));
                    stream.audio_codec = None
                }
                result.push(stream);
            }
        }
    }
    result
}
fn meta(html: &str, name: &str) -> Option<String> {
    let document = Html::parse_document(html);
    let selector = Selector::parse("meta[property],meta[name]").ok()?;
    document
        .select(&selector)
        .find(|element| {
            element
                .value()
                .attr("property")
                .or_else(|| element.value().attr("name"))
                == Some(name)
        })
        .and_then(|element| element.value().attr("content"))
        .map(str::to_owned)
}
fn parse_html(origin: &Url, html: &str) -> Result<Media> {
    let mut media = base_media(origin);
    media.title = meta(html, "og:title")
        .or_else(|| {
            let document = Html::parse_document(html);
            let selector = Selector::parse("title").ok()?;
            document
                .select(&selector)
                .next()
                .map(|element| element.text().collect::<Vec<_>>().join(""))
        })
        .unwrap_or_else(|| media.title.clone());
    media.description = meta(html, "og:description")
        .or_else(|| meta(html, "description"))
        .unwrap_or_default();
    media.thumbnail = meta(html, "og:image").unwrap_or_default();
    let document = Html::parse_document(html);
    let selector =
        Selector::parse("video[src],audio[src],video source[src],audio source[src]").unwrap();
    for (index, element) in document.select(&selector).enumerate() {
        let value = element.value().attr("src").unwrap_or_default();
        if value.is_empty() {
            continue;
        }
        let audio = element.value().name() == "audio"
            || element
                .ancestors()
                .filter_map(scraper::ElementRef::wrap)
                .any(|parent| parent.value().name() == "audio");
        let mime =
            element
                .value()
                .attr("type")
                .unwrap_or(if audio { "audio/mp4" } else { "video/mp4" });
        let mut stream = format(origin, &format!("html5-{index}"), value, mime, audio)?;
        stream.width = element.value().attr("width").and_then(|v| v.parse().ok());
        stream.height = element.value().attr("height").and_then(|v| v.parse().ok());
        media.formats.push(stream);
        if audio {
            media.kind = MediaKind::Audio
        }
    }
    let selector = Selector::parse("track[src]").unwrap();
    for track in document.select(&selector) {
        if !matches!(
            track.value().attr("kind"),
            None | Some("subtitles" | "captions")
        ) {
            continue;
        }
        let value = track.value().attr("src").unwrap_or_default();
        if !value.is_empty() {
            media.subtitles.push(Subtitle {
                language: track.value().attr("srclang").unwrap_or("und").into(),
                title: track.value().attr("label").unwrap_or_default().into(),
                url: media_address(origin, value)?,
                ext: "vtt".into(),
                ..Default::default()
            });
        }
    }
    let selector = Selector::parse("script[type='application/ld+json']").unwrap();
    for script in document.select(&selector) {
        if let Ok(data) = serde_json::from_str::<Value>(&script.text().collect::<String>()) {
            parse_jsonld(origin, &data, &mut media);
        }
    }
    // Tumblr's NPF video blocks provide actual media URLs; OpenGraph image/video embeds do not.
    let selector=Selector::parse("script[type='application/json'],script[id='___INITIAL_STATE___'],script[id='__NEXT_DATA__']").unwrap();
    for script in document.select(&selector) {
        if let Ok(data) = serde_json::from_str::<Value>(&script.text().collect::<String>()) {
            if let Some(post_id) = tumblr_post_id(origin) {
                objects(&data, 0, &mut |object| {
                    if object
                        .get("idString")
                        .or_else(|| object.get("id"))
                        .is_some_and(|id| {
                            id.as_str() == Some(post_id)
                                || id.as_u64().is_some_and(|id| id.to_string() == post_id)
                        })
                        && let Some(content) = object.get("content")
                    {
                        parse_npf(origin, content, &mut media);
                    }
                });
            } else {
                parse_npf(origin, &data, &mut media);
            }
        }
    }
    if let Some(id) = tumblr_post_id(origin)
        && (media.title.starts_with('@') || media.title.starts_with("Post by @"))
    {
        let title = Selector::parse("title").unwrap();
        let caption = document
            .select(&title)
            .next()
            .map(|e| e.text().collect::<String>())
            .unwrap_or_default();
        let first = caption
            .lines()
            .next()
            .unwrap_or_default()
            .split(" – @")
            .next()
            .unwrap_or_default()
            .trim();
        media.title = if first.is_empty() || first.starts_with('@') {
            format!("Tumblr {id}")
        } else {
            first.to_owned()
        };
    }
    let mut seen = HashSet::new();
    media
        .formats
        .retain(|stream| seen.insert(stream.url.clone()));
    Ok(media)
}
fn tumblr_player<'a>(data: &'a Value, id: &str) -> Option<(&'a Value, &'a str)> {
    let post = data["posts"].as_array()?.iter().find(|p| {
        (p["id"] == id || p["id"].as_u64().is_some_and(|n| n.to_string() == id))
            && p["state"].as_str().is_none_or(|s| s == "published")
    })?;
    ["video-player", "regular-body"]
        .into_iter()
        .find_map(|key| post[key].as_str().filter(|s| !s.trim().is_empty()))
        .map(|html| (post, html))
}

fn tumblr_post_id(url: &Url) -> Option<&str> {
    let host = url.host_str()?;
    if !domain(host, "tumblr.com") {
        return None;
    }
    let mut parts = url.path_segments()?.filter(|part| !part.is_empty());
    let id = if matches!(host, "www.tumblr.com" | "tumblr.com") {
        parts.nth(1)?
    } else {
        parts.find(|part| *part == "post")?;
        parts.next()?
    };
    (!id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())).then_some(id)
}
fn parse_npf(origin: &Url, data: &Value, media: &mut Media) {
    objects(data, 0, &mut |object| {
        if object.get("type").and_then(Value::as_str) == Some("video")
            && let Some(value) = object
                .get("media")
                .and_then(|media| media.get("url"))
                .and_then(Value::as_str)
            && let Ok(stream) = format(
                origin,
                &format!("npf-{}", media.formats.len()),
                value,
                "video/mp4",
                false,
            )
        {
            media.formats.push(stream);
        }
    });
}
fn parse_jsonld(origin: &Url, data: &Value, media: &mut Media) {
    objects(data, 0, &mut |object| {
        let types = object.get("@type");
        let is_type = |name: &str| {
            types.is_some_and(|value| {
                value.as_str() == Some(name)
                    || value
                        .as_array()
                        .is_some_and(|list| list.iter().any(|value| value.as_str() == Some(name)))
            })
        };
        if (is_type("VideoObject") || is_type("AudioObject"))
            && let Some(post_id) = tumblr_post_id(origin)
            && !object
                .get("mainEntityOfPage")
                .and_then(|page| {
                    page.as_str()
                        .or_else(|| page.get("@id").and_then(Value::as_str))
                })
                .and_then(|page| origin.join(page).ok())
                .is_some_and(|page| tumblr_post_id(&page) == Some(post_id))
        {
            return;
        }
        if (is_type("VideoObject") || is_type("AudioObject"))
            && let Some(value) = object.get("contentUrl").and_then(Value::as_str)
        {
            let audio = is_type("AudioObject");
            if let Ok(stream) = format(
                origin,
                &format!("jsonld-{}", media.formats.len()),
                value,
                object
                    .get("encodingFormat")
                    .and_then(Value::as_str)
                    .unwrap_or(if audio { "audio/mp4" } else { "video/mp4" }),
                audio,
            ) {
                media.formats.push(stream);
                if audio {
                    media.kind = MediaKind::Audio
                }
                if let Some(title) = object.get("name").and_then(Value::as_str) {
                    media.title = title.into()
                }
                if let Some(value) = object.get("duration").and_then(duration) {
                    media.duration = Some(value)
                }
                if let Some(value) = object.get("thumbnailUrl").and_then(|value| {
                    value.as_str().or_else(|| {
                        value
                            .as_array()
                            .and_then(|values| values.first())
                            .and_then(Value::as_str)
                    })
                }) {
                    media.thumbnail = value.into()
                }
            }
        }
        if is_type("ItemList")
            && let Some(items) = object.get("itemListElement").and_then(Value::as_array)
        {
            for item in items {
                let item = item.get("item").unwrap_or(item);
                let address = item
                    .get("url")
                    .or_else(|| item.get("@id"))
                    .and_then(Value::as_str);
                if let Some(address) = address
                    && let Ok(url) = origin.join(address)
                    && crate::validate_url(url.as_str()).is_ok()
                {
                    media.entries.push(Entry {
                        id: id_from_path(&url),
                        url: url.to_string(),
                        title: text(item, "name"),
                        duration: item.get("duration").and_then(duration),
                        thumbnail: text(item, "thumbnailUrl"),
                    });
                }
            }
            if !media.entries.is_empty() {
                media.kind = MediaKind::Playlist
            }
        }
    });
}
fn videohub_embed(html: &str) -> Result<Option<(u64, u64, String)>> {
    let document = Html::parse_document(html);
    let selector = Selector::parse("video-player[data-title-id][data-publisher-id]").unwrap();
    let Some(player) = document.select(&selector).next() else {
        return Ok(None);
    };
    let number = |key| {
        player
            .value()
            .attr(key)
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|id| *id > 0)
    };
    let title = number("data-title-id")
        .ok_or_else(|| anyhow!("Некорректный идентификатор видео плеера"))?;
    let publisher = number("data-publisher-id")
        .ok_or_else(|| anyhow!("Некорректный идентификатор поставщика плеера"))?;
    let aggregator = player.value().attr("data-aggregator").unwrap_or("kp");
    ensure!(
        !aggregator.is_empty()
            && aggregator.len() <= 16
            && aggregator
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-'),
        "Некорректный каталог плеера"
    );
    Ok(Some((title, publisher, aggregator.to_owned())))
}

fn parse_videohub(origin: &Url, playlist: &Value, data: &Value) -> Result<Media> {
    let mut media = base_media(origin);
    media.title = text(playlist, "titleName");
    media.duration =
        number(&data["duration"]).filter(|seconds| seconds.is_finite() && *seconds > 0.0);
    media.thumbnail = text(data, "thumbUrl");
    for (key, height) in [
        ("mpeg4kUrl", 2160),
        ("mpeg2kUrl", 1440),
        ("mpegFullHdUrl", 1080),
        ("mpegHighUrl", 720),
        ("mpegMediumUrl", 480),
        ("mpegLowUrl", 360),
        ("mpegLowestUrl", 240),
        ("mpegTinyUrl", 144),
    ] {
        if let Some(address) = data["sources"][key]
            .as_str()
            .filter(|address| !address.is_empty())
        {
            let mut stream = format(origin, key, address, "video/mp4", false)?;
            stream.height = Some(height);
            media.formats.push(stream);
        }
    }
    finish(media)
}

fn embedded_player(origin: &Url, html: &str) -> Option<Url> {
    let document = Html::parse_document(html);
    let selector = Selector::parse("iframe[src],embed[src]").ok()?;
    for element in document.select(&selector) {
        let target = origin.join(element.value().attr("src")?).ok()?;
        let host = target.host_str()?;
        if [
            "youtube.com",
            "youtube-nocookie.com",
            "vimeo.com",
            "dailymotion.com",
            "rumble.com",
        ]
        .iter()
        .any(|base| domain(host, base))
        {
            return Some(target);
        }
    }
    None
}
fn duration(value: &Value) -> Option<f64> {
    if let Some(number) = number(value) {
        return Some(number);
    }
    let value = value.as_str()?;
    if value.starts_with('P') {
        let pattern=Regex::new(r"^P(?:(\d+(?:\.\d+)?)D)?(?:T(?:(\d+(?:\.\d+)?)H)?(?:(\d+(?:\.\d+)?)M)?(?:(\d+(?:\.\d+)?)S)?)?$").ok()?;
        let groups = pattern.captures(value)?;
        let multipliers = [86400., 3600., 60., 1.];
        let mut total = 0.;
        let mut found = false;
        for (index, multiplier) in multipliers.into_iter().enumerate() {
            if let Some(part) = groups.get(index + 1) {
                total += part.as_str().parse::<f64>().ok()? * multiplier;
                found = true
            }
        }
        return found.then_some(total);
    }
    let parts = value
        .split(':')
        .map(str::parse::<f64>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .ok()?;
    if (2..=3).contains(&parts.len()) {
        Some(parts.into_iter().fold(0., |value, part| value * 60. + part))
    } else {
        None
    }
}

impl Catalog {
    async fn flickr_api(
        &self,
        key: &str,
        method: &str,
        parameters: &[(&str, &str)],
    ) -> Result<Value> {
        let mut endpoint = api_url(
            "https://api.flickr.com/services/rest/",
            &[
                ("method", method),
                ("api_key", key),
                ("format", "json"),
                ("nojsoncallback", "1"),
            ],
        )?;
        endpoint
            .query_pairs_mut()
            .extend_pairs(parameters.iter().copied());
        let value = self.get_json(endpoint).await?;
        ensure!(
            value["stat"] == "ok",
            "Flickr: метод API отказал в доступе или контент недоступен"
        );
        Ok(value)
    }
    async fn flickr(&self, url: &Url, auth: &Auth) -> Result<Media> {
        let mut origin = url.clone();
        if url.host_str() == Some("flic.kr") {
            origin = self.source_get(url, url, auth).await?.url().clone();
            ensure!(
                domain(origin.host_str().unwrap_or_default(), "flickr.com"),
                "Flickr: короткая ссылка ведёт на другой сервис"
            );
        }
        // The public player also works when Flickr's REST metadata service is down.
        let parts: Vec<_> = origin
            .path_segments()
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect();
        if let ["photos", _, id] = parts.as_slice()
            && id.bytes().all(|ch| ch.is_ascii_digit())
            && auth.cookie_header.is_empty()
        {
            let embed = Url::parse(&format!("https://embedr.flickr.com/photos/{id}"))?;
            if let Ok(response) = self.source_get(&embed, &embed, auth).await
                && response.url().host_str() == Some("embedr.flickr.com")
                && let Ok(html) = body(response).await
                && let Some(media) = flickr_player(&origin, id, &html)
            {
                return Ok(media);
            }
        }
        let page = body(self.source_get(&origin, url, auth).await?).await?;
        let mut key = capture(&page, r#"api\.site_key\s*=\s*["']([A-Za-z0-9]+)["']"#);
        if key.is_none() {
            let app = body(
                self.source_get(
                    &Url::parse("https://www.flickr.com/explore")?,
                    url,
                    &Auth::default(),
                )
                .await?,
            )
            .await?;
            key = capture(&app, r#"api\.site_key\s*=\s*["']([A-Za-z0-9]+)["']"#);
        }
        let key =
            key.ok_or_else(|| anyhow!("Flickr: текущий публичный API identifier не найден"))?;
        if let Some(index) = parts
            .iter()
            .position(|part| *part == "albums" || *part == "sets")
        {
            let id = parts.get(index + 1).copied().unwrap_or_default();
            ensure!(
                !id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit()),
                "Flickr: неверный photoset id"
            );
            let mut media = base_media(&origin);
            media.kind = MediaKind::Playlist;
            for page in 1..=100 {
                let value = self
                    .flickr_api(
                        &key,
                        "flickr.photosets.getPhotos",
                        &[
                            ("photoset_id", id),
                            ("media", "videos"),
                            ("extras", "media,url_m"),
                            ("per_page", "500"),
                            ("page", &page.to_string()),
                        ],
                    )
                    .await?;
                let set = &value["photoset"];
                media.title = text(set, "title");
                let list = set["photo"]
                    .as_array()
                    .ok_or_else(|| anyhow!("Flickr: не распознан список videos"))?;
                for item in list.iter().filter(|item| item["media"] == "video") {
                    media.entries.push(flickr_entry(item, &text(set, "owner")));
                }
                ensure!(
                    media.entries.len() <= ENTRY_LIMIT,
                    "Flickr: photoset превышает 10000 видео"
                );
                if uint(&set["pages"]).is_none_or(|pages| page >= pages) {
                    return finish(media);
                }
            }
            bail!("Flickr: photoset не выгружен полностью после 100 страниц")
        }
        if parts.first().copied() == Some("photos")
            && parts
                .get(2)
                .is_some_and(|id| id.chars().all(|ch| ch.is_ascii_digit()))
        {
            let id = parts[2];
            let info = self
                .flickr_api(&key, "flickr.photos.getInfo", &[("photo_id", id)])
                .await?;
            ensure!(
                info["photo"]["media"] == "video",
                "Flickr: ссылка ведёт на фотографию"
            );
            let secret = text(&info["photo"], "secret");
            let streams = self
                .flickr_api(
                    &key,
                    "flickr.video.getStreamInfo",
                    &[("photo_id", id), ("secret", &secret)],
                )
                .await?;
            return parse_flickr(&origin, &info, &streams);
        }
        ensure!(
            parts.first().copied() == Some("photos") && parts.len() >= 2,
            "Flickr: нужна ссылка видео, photoset или photostream"
        );
        let lookup = self
            .flickr_api(&key, "flickr.urls.lookupUser", &[("url", origin.as_str())])
            .await?;
        let id = text(&lookup["user"], "id");
        ensure!(!id.is_empty(), "Flickr: photostream не найден");
        let mut media = base_media(&origin);
        media.kind = MediaKind::Channel;
        media.channel_id = id.clone();
        media.title = text(&lookup["user"]["username"], "_content");
        media.channel_title = media.title.clone();
        for page in 1..=100 {
            let value = self
                .flickr_api(
                    &key,
                    "flickr.people.getPublicPhotos",
                    &[
                        ("user_id", &id),
                        ("extras", "media,url_m"),
                        ("per_page", "500"),
                        ("page", &page.to_string()),
                    ],
                )
                .await?;
            let list = value["photos"]["photo"]
                .as_array()
                .ok_or_else(|| anyhow!("Flickr: photostream не распознан"))?;
            for item in list.iter().filter(|item| item["media"] == "video") {
                media.entries.push(flickr_entry(item, &id));
            }
            ensure!(
                media.entries.len() <= ENTRY_LIMIT,
                "Flickr: photostream превышает 10000 видео"
            );
            if uint(&value["photos"]["pages"]).is_none_or(|pages| page >= pages) {
                return finish(media);
            }
        }
        bail!("Flickr: photostream не выгружен полностью после 100 страниц")
    }
    async fn tumblr(&self, url: &Url, auth: &Auth, depth: u8) -> Result<Media> {
        let id = tumblr_post_id(url);
        match self.source_get(url, url, auth).await {
            Ok(response) => {
                let direct = parse_html(url, &body(response).await?)?;
                if !direct.formats.is_empty() {
                    return finish(direct);
                }
            }
            // The public post API is hosted on the blog subdomain. Never retry a denial.
            Err(e)
                if id.is_some()
                    && auth.cookie_header.is_empty()
                    && e.downcast_ref::<reqwest::Error>()
                        .is_some_and(|cause| cause.is_connect() || cause.is_timeout()) => {}
            Err(e) => return Err(e),
        }
        let host = url.host_str().unwrap_or_default();
        let parts: Vec<_> = url
            .path_segments()
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect();
        let blog = if host == "www.tumblr.com" || host == "tumblr.com" {
            parts.first().copied().unwrap_or_default()
        } else {
            host.strip_suffix(".tumblr.com").unwrap_or_default()
        };
        ensure!(
            !blog.is_empty()
                && blog
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-'),
            "Tumblr: неверный blog id"
        );
        let endpoint = api_url(
            &format!("https://{blog}.tumblr.com/api/read/json"),
            &[("type", "video"), ("num", "50")],
        )?;
        if let Some(id) = id {
            let mut endpoint = endpoint;
            endpoint.query_pairs_mut().append_pair("id", id);
            let payload = body(self.source_get(&endpoint, url, auth).await?).await?;
            let data = json_after(&payload, "tumblr_api_read")
                .ok_or_else(|| anyhow!("Tumblr: публичный video API не распознан"))?;
            let (post, player) = tumblr_player(&data, id)
                .ok_or_else(|| anyhow!("Tumblr: в указанном посте нет доступного видео"))?;
            let mut media = parse_html(url, player)?;
            let title = html_text(&text(post, "video-caption"));
            media.title = if title.is_empty() {
                format!("Tumblr {id}")
            } else {
                title
            };
            if !media.formats.is_empty() {
                return finish(media);
            }
            if let Some(embed) = embedded_player(url, player) {
                return Box::pin(self.inspect_inner(embed.as_str(), &Auth::default(), depth + 1))
                    .await;
            }
            bail!("Tumblr: пост не содержит поддерживаемого video player")
        }
        let mut media = base_media(url);
        media.kind = MediaKind::Channel;
        let mut start = 0;
        loop {
            let mut endpoint = endpoint.clone();
            endpoint
                .query_pairs_mut()
                .append_pair("start", &start.to_string());
            let payload = body(self.source_get(&endpoint, url, auth).await?).await?;
            let data = json_after(&payload, "tumblr_api_read")
                .ok_or_else(|| anyhow!("Tumblr: публичный video API не распознан"))?;
            media.title = text(&data["tumblelog"], "title");
            let posts = data["posts"]
                .as_array()
                .ok_or_else(|| anyhow!("Tumblr: список posts недоступен"))?;
            for post in posts {
                let address = text(post, "url");
                if !address.is_empty() {
                    media.entries.push(Entry {
                        id: text(post, "id"),
                        url: address,
                        title: html_text(&text(post, "video-caption")),
                        ..Default::default()
                    });
                }
            }
            start += posts.len();
            ensure!(
                media.entries.len() <= ENTRY_LIMIT,
                "Tumblr: blog превышает 10000 видео"
            );
            if posts.len() < 50
                || uint(&data["posts-total"]).is_some_and(|total| start as u64 >= total)
            {
                break;
            }
            ensure!(!posts.is_empty(), "Tumblr: пустая страница продолжения");
        }
        finish(media)
    }
}
fn flickr_entry(item: &Value, owner: &str) -> Entry {
    let id = text(item, "id");
    Entry {
        id: id.clone(),
        url: format!("https://www.flickr.com/photos/{owner}/{id}"),
        title: text(item, "title"),
        thumbnail: text(item, "url_m"),
        ..Default::default()
    }
}
fn flickr_player(origin: &Url, id: &str, html: &str) -> Option<Media> {
    let mut media = parse_html(origin, html).ok()?;
    media.formats.retain_mut(|stream| {
        let Ok(url) = crate::validate_url(&stream.url) else {
            return false;
        };
        let path: Vec<_> = url.path().trim_end_matches('/').split('/').collect();
        let ["", "photos", _, photo_id, "play", quality, _] = path.as_slice() else {
            return false;
        };
        if *photo_id != id || url.scheme() != "https" || url.host_str() != Some("www.flickr.com") {
            return false;
        }
        stream.height = quality.strip_suffix('p').and_then(|v| v.parse().ok());
        true
    });
    media.id = id.to_owned();
    media.entries.clear();
    finish(media).ok()
}

fn parse_flickr(origin: &Url, info: &Value, payload: &Value) -> Result<Media> {
    ensure!(
        info["stat"] == "ok" && payload["stat"] == "ok",
        "Flickr: видео недоступно"
    );
    let photo = &info["photo"];
    let mut media = base_media(origin);
    media.id = text(photo, "id");
    media.title = text(&photo["title"], "_content");
    media.description = html_text(&text(&photo["description"], "_content"));
    media.duration = number(&photo["video"]["duration"]);
    media.channel_id = text(&photo["owner"], "nsid");
    media.channel_title = text(&photo["owner"], "username");
    media.thumbnail = format!(
        "https://live.staticflickr.com/{}/{}_{}_b.jpg",
        text(photo, "server"),
        media.id,
        text(photo, "secret")
    );
    if let Some(list) = payload.pointer("/streams/stream").and_then(Value::as_array) {
        for item in list {
            let value = text(item, "_content");
            if value.is_empty() {
                continue;
            }
            let kind = text(item, "type");
            let mut stream = format(
                origin,
                &kind,
                &value,
                if kind == "hls" {
                    "application/vnd.apple.mpegurl"
                } else {
                    "video/mp4"
                },
                false,
            )?;
            stream.height = kind.trim_end_matches('p').parse().ok();
            media.formats.push(stream);
        }
    }
    finish(media)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedded_videohub_preserves_source_and_rejects_invalid_provider_data() {
        let source = origin("example.com");
        assert_eq!(videohub_embed("<video-player data-title-id='42' data-publisher-id='17' data-aggregator='kp'></video-player>").unwrap(), Some((42, 17, "kp".into())));
        for invalid in [
            "<video-player data-title-id='0' data-publisher-id='17'></video-player>",
            "<video-player data-title-id='42&evil=1' data-publisher-id='17'></video-player>",
            "<video-player data-title-id='42' data-publisher-id='17' data-aggregator='../bad'></video-player>",
        ] {
            assert!(videohub_embed(invalid).is_err());
        }
        let playlist = json!({"titleName":"Public sample"});
        let mut data = json!({"duration":60,"thumbUrl":"https://cdn.example.com/thumb.jpg","sources":{"mpegFullHdUrl":"https://cdn.example.com/video.mp4"}});
        let media = parse_videohub(&source, &playlist, &data).unwrap();
        assert_eq!(media.url, source.as_str());
        assert_eq!(media.title, "Public sample");
        assert_eq!(media.duration, Some(60.));
        assert_eq!(media.formats.len(), 1);
        assert_eq!(media.formats[0].height, Some(1080));
        assert!(media.formats[0].has_audio());
        data["sources"]["mpegFullHdUrl"] = json!("file:///etc/passwd");
        assert!(parse_videohub(&source, &playlist, &data).is_err());
        assert!(parse_videohub(&source, &playlist, &json!({"sources":{}})).is_err());
    }
    fn fixture(name: &str) -> Value {
        let data: Value =
            serde_json::from_str(include_str!("../tests/catalog/fixtures.json")).unwrap();
        data[name].clone()
    }
    fn origin(host: &str) -> Url {
        Url::parse(&format!("https://{host}/video/fixture?private=placeholder")).unwrap()
    }
    #[test]
    fn vimeo_formats_and_subtitles() {
        let media = parse_vimeo(&origin("vimeo.com"), &fixture("vimeo")).unwrap();
        assert_eq!(media.formats.len(), 3);
        assert_eq!(media.subtitles.len(), 1);
        assert_eq!(media.duration, Some(62.));
        assert_eq!(media.formats[0].height, Some(720));
        assert_eq!(media.formats[0].headers["Referer"], "https://vimeo.com/");
    }
    #[test]
    fn dailymotion_hls_and_subtitles() {
        let media =
            parse_dailymotion(&origin("www.dailymotion.com"), &fixture("dailymotion")).unwrap();
        assert_eq!(media.formats[0].protocol, Protocol::Hls);
        assert_eq!(media.subtitles[0].language, "en");
        assert_eq!(media.channel_title, "Channel");
        assert!(!media.thumbnail.is_empty());
    }
    #[test]
    fn soundcloud_metadata_milliseconds_and_entries() {
        let data = fixture("soundcloud");
        let media = soundcloud_metadata(&origin("soundcloud.com"), &data);
        assert_eq!(media.duration, Some(65.));
        let entry = soundcloud_entry(&data);
        assert_eq!(entry.url, "https://soundcloud.com/channel/track");
        assert_eq!(entry.duration, Some(65.));
    }
    #[test]
    fn twitch_vod_and_clip_formats() {
        let media = parse_twitch_vod(&origin("www.twitch.tv"), &fixture("twitch")).unwrap();
        assert_eq!(media.formats[0].protocol, Protocol::Hls);
        assert_eq!(
            Url::parse(&media.formats[0].url).unwrap().host_str(),
            Some("usher.ttvnw.net")
        );
        let clip = parse_twitch_clip(&origin("clips.twitch.tv"), &fixture("twitch_clip")).unwrap();
        assert_eq!(clip.formats[0].height, Some(720));
        assert_eq!(clip.formats[0].fps, Some(60.));
    }
    #[test]
    fn bilibili_keeps_separate_audio_and_video() {
        let data = fixture("bilibili");
        let media =
            parse_bilibili(&origin("www.bilibili.com"), &data["view"], &data["play"]).unwrap();
        assert_eq!(media.formats.len(), 2);
        assert!(media.formats[0].has_video() && !media.formats[0].has_audio());
        assert!(media.formats[1].has_audio() && !media.formats[1].has_video());
        assert!((media.formats[0].fps.unwrap() - 59.940).abs() < 0.01);
        assert!(
            media
                .formats
                .iter()
                .all(|format| format.headers["Range"] == "bytes=0-")
        );
    }
    #[test]
    fn rumble_quality_metadata_and_captions() {
        let media = parse_rumble(&origin("rumble.com"), &fixture("rumble")).unwrap();
        assert_eq!(media.formats[0].height, Some(360));
        assert_eq!(media.formats[0].size, Some(1000000));
        assert_eq!(media.subtitles[0].language, "en");
    }
    #[test]
    fn bitchute_metadata_and_media_are_both_required() {
        let data = fixture("bitchute");
        let media = parse_bitchute(
            &origin("www.bitchute.com"),
            &data["metadata"],
            &data["payload"],
        )
        .unwrap();
        assert_eq!(media.duration, Some(90.));
        assert!(
            parse_bitchute(&origin("www.bitchute.com"), &data["metadata"], &json!({})).is_err()
        );
    }
    #[test]
    fn nico_current_server_response_schema() {
        let data = fixture("nico");
        let raw = json!({"data":{"response":{"$watchV4":{"data":data}}}})
            .to_string()
            .replace('&', "&amp;")
            .replace('"', "&quot;");
        let html = format!("<meta name=\"server-response\" content=\"{raw}\">");
        let data = nico_metadata(&html).unwrap();
        let media = parse_nico_metadata(&origin("www.nicovideo.jp"), &data);
        assert_eq!(media.id, "sm9");
        assert_eq!(media.duration, Some(100.));
        assert_eq!(media.description, "Video description");
    }
    #[test]
    fn likee_video_info_and_errors() {
        let media = parse_likee(&origin("likee.video"), &fixture("likee"), "").unwrap();
        assert_eq!(media.duration, Some(15.));
        assert_eq!(media.id, "123456789");
        assert!(parse_likee(&origin("likee.video"), &json!({"code":40004}), "").is_err());
    }
    #[test]
    fn naver_clip_requires_the_requested_public_video() {
        let id = "13777575B2AB6DB852D80298BD90FA246E42";
        let url = Url::parse(&format!(
            "https://m.naver.com/shorts/?seedMediaId={id}&serviceType=NTV"
        ))
        .unwrap();
        assert_eq!(naver_clip_id(&url).as_deref(), Some(id));
        assert!(
            naver_clip_id(
                &Url::parse("https://m.naver.com/shorts/?seedMediaId=bad&serviceType=NTV").unwrap()
            )
            .is_none()
        );
        let mut data = json!({"card":{"content":{"serviceType":"NTV","mediaId":id,"vod":{
        "playable":true,"playback":{"MPD":[{"@nvod:videoId":id,"@type":"static",
        "@mediaPresentationDuration":"PT4M13.483S","Period":[{"AdaptationSet":[
            {"@mimeType":"video/mp4","Representation":[{"@codecs":"avc1,mp4a.40.2",
            "@height":"720","BaseURL":["https://example.org/movie.mp4"]}]}
        ]}]}]}}}}});
        let media = parse_naver_clip(&url, id, &data).unwrap();
        assert_eq!(media.formats[0].height, Some(720));
        assert_eq!(media.duration, Some(253.483));
        assert!(parse_naver_clip(&url, "other", &data).is_err());
        assert!(
            parse_naver_clip(
                &Url::parse("https://tv.naver.com/v/123").unwrap(),
                id,
                &data
            )
            .is_err()
        );
        data["card"]["content"]["vod"]["playback"]["MPD"][0]["Period"][0]["ContentProtection"] =
            json!([{}]);
        assert!(parse_naver_clip(&url, id, &data).is_err());
        data["card"]["content"]["vod"]["playable"] = json!(false);
        assert!(parse_naver_clip(&url, id, &data).is_err());
    }

    #[test]
    fn naver_legacy_ticket_and_vod() {
        assert_eq!(
            naver_ticket(r#"{"videoId":"ABCD","inKey":"fixture-key"}"#),
            Some(("ABCD".into(), "fixture-key".into()))
        );
        let media = parse_naver(&origin("tv.naver.com"), &fixture("naver")).unwrap();
        assert_eq!(media.formats[0].height, Some(720));
        assert_eq!(media.subtitles[0].language, "ko");
    }
    #[test]
    fn flickr_embed_only_accepts_the_requested_video() {
        let url = Url::parse("https://www.flickr.com/photos/example/123").unwrap();
        let player = r#"<title>Test</title><video src="https://www.flickr.com/photos/example/123/play/720p/abc/"></video>"#;
        let media = flickr_player(&url, "123", player).unwrap();
        assert_eq!(media.title, "Test");
        assert_eq!(media.formats[0].height, Some(720));
        assert!(flickr_player(&url, "456", player).is_none());
        assert!(
            flickr_player(
                &url,
                "123",
                &player.replace("www.flickr.com", "www.flickr.com.invalid")
            )
            .is_none()
        );
        assert!(flickr_player(&url, "123", "<img src='photo.jpg'>").is_none());
    }

    #[test]
    fn flickr_approved_video_streams() {
        let data = fixture("flickr");
        let media =
            parse_flickr(&origin("www.flickr.com"), &data["info"], &data["streams"]).unwrap();
        assert_eq!(media.formats.len(), 2);
        assert_eq!(media.formats[0].height, Some(720));
        assert_eq!(media.formats[1].protocol, Protocol::Hls);
    }
    #[test]
    fn tiktok_current_hydration_and_missing_playback() {
        let item = fixture("tiktok");
        let payload =
            json!({"__DEFAULT_SCOPE__":{"webapp.video-detail":{"itemInfo":{"itemStruct":item}}}});
        let page = format!(
            "<script id=\"__UNIVERSAL_DATA_FOR_REHYDRATION__\" type=\"application/json\">{payload}</script>"
        );
        let media = parse_tiktok(
            &Url::parse("https://www.tiktok.com/@channel/video/123456789").unwrap(),
            &page,
        )
        .unwrap();
        assert_eq!(media.formats.len(), 3);
        assert_eq!(media.subtitles[0].language, "en");
        let signed = Url::parse(
            &media.formats.iter().find(|f| f.id == "playAddr").unwrap().url,
        )
        .unwrap();
        assert!(
            signed
                .query_pairs()
                .any(|(key, value)| key == "signature" && value == "fixture")
        );
        assert!(!signed.query_pairs().any(|(key, _)| key.starts_with("amp;")));
        assert!(parse_tiktok(&origin("www.tiktok.com"), "<title>Login</title>").is_err());
    }
    #[test]
    fn tiktok_region_block_is_not_reported_as_a_login_problem() {
        let origin = Url::parse(
            "https://www.tiktok.com/@kaito.tsukiyama/video/7712781929002634502?is_from_webapp=1&sender_device=pc",
        )
        .unwrap();
        let payload = json!({"__DEFAULT_SCOPE__": {"webapp.video-detail": {
            "statusCode": 10204,
            "statusMsg": "ru_cross_border_block,ru_watch_video",
        }}});
        let page = format!("<script id=\"__UNIVERSAL_DATA_FOR_REHYDRATION__\">{payload}</script>");
        assert_eq!(
            parse_tiktok(&origin, &page).err().unwrap().to_string(),
            "TikTok ограничил просмотр этого видео в регионе вашего подключения"
        );
    }

    #[test]
    fn tiktok_other_missing_video_is_not_reported_as_a_region_block() {
        let payload = json!({"__DEFAULT_SCOPE__": {"webapp.video-detail": {
            "statusCode": 10204,
            "statusMsg": "item not found",
        }}});
        let page = format!("<script id=\"__UNIVERSAL_DATA_FOR_REHYDRATION__\">{payload}</script>");
        let error = parse_tiktok(&origin("www.tiktok.com"), &page)
            .err()
            .unwrap()
            .to_string();
        assert_eq!(error, "TikTok не предоставил данные об этом видео");
    }

    #[test]
    fn tiktok_dash_video_selects_separate_audio() {
        let item = json!({"id":"123456789","video":{
            "duration":148,"width":576,"height":640,
            "playAddr":"https://media.example/muxed.mp4",
            "bitrateInfo":[{"Format":"dash","CodecType":"h265_hvc1","Bitrate":489724,
                "PlayAddr":{"Width":720,"Height":800,"UrlList":["https://media.example/video.mp4"]}}],
            "bitrateAudioInfo":[{"Bitrate":65008,"MediaType":"audio","Format":"dash",
                "AudioDataSize":"1209583","UrlList":{"MainUrl":"https://media.example/audio.m4a"}}]
        }});
        let payload =
            json!({"__DEFAULT_SCOPE__":{"webapp.video-detail":{"itemInfo":{"itemStruct":item}}}});
        let page = format!("<script id=\"__UNIVERSAL_DATA_FOR_REHYDRATION__\">{payload}</script>");
        let media = parse_tiktok(
            &Url::parse("https://www.tiktok.com/@channel/video/123456789").unwrap(),
            &page,
        )
        .unwrap();
        let video = media.formats.iter().find(|f| f.id == "bitrate-0").unwrap();
        assert!(
            !video.has_audio(),
            "TikTok DASH video was incorrectly marked as muxed"
        );
        let selected = crate::choose_formats(&media.formats, &crate::Selection::default()).unwrap();
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].id, "bitrate-0");
        assert_eq!(selected[1].url, "https://media.example/audio.m4a");
        assert!(!selected[1].has_video());
        assert_eq!(selected[1].size, Some(1209583));
    }
    #[test]
    fn facebook_native_urls_and_inline_dash() {
        let page = r#"<meta property="og:title" content="Fixture"><script type="application/json">{"browser_native_hd_url":"https://media.example/video.mp4","playable_duration_in_ms":10000}</script>"#;
        let media = parse_facebook(&origin("www.facebook.com"), page).unwrap();
        assert_eq!(media.formats.len(), 1);
        assert_eq!(media.duration, Some(10.));
        let mpd = r#"<MPD><Period><AdaptationSet mimeType="video/mp4" codecs="avc1.640028"><Representation width="1280" height="720"><BaseURL>https://media.example/video.mp4?a=1&amp;b=2</BaseURL><SegmentBase/></Representation></AdaptationSet><AdaptationSet mimeType="audio/mp4" codecs="mp4a.40.2"><Representation><BaseURL>https://media.example/audio.mp4</BaseURL><SegmentBase/></Representation></AdaptationSet></Period></MPD>"#;
        let formats = inline_dash(&origin("www.facebook.com"), mpd);
        assert_eq!(formats.len(), 2);
        assert!(formats[0].has_video() && !formats[0].has_audio());
        assert!(formats[1].has_audio() && !formats[1].has_video());
    }
    #[test]
    fn generic_html5_jsonld_and_tumblr_npf() {
        let page = r#"<title>Fixture</title><video><source src="/media/video.mp4" type="video/mp4"><track src="/sub.vtt" kind="subtitles" srclang="en"></video><script type="application/ld+json">{"@type":"VideoObject","name":"Schema fixture","duration":"PT1M2.5S","contentUrl":"https://media.example/schema.mp4"}</script><script type="application/json">{"content":[{"type":"video","media":{"url":"https://media.example/npf.mp4"}}]}</script>"#;
        let media = parse_html(&origin("staff.tumblr.com"), page).unwrap();
        assert_eq!(media.formats.len(), 3);
        assert_eq!(media.duration, Some(62.5));
        assert_eq!(media.subtitles.len(), 1);
        let image_only = r#"<meta property="og:title" content="Title only"><meta property="og:image" content="https://media.example/poster.jpg"><meta property="og:video" content="https://example.com/player.html">"#;
        assert!(
            parse_html(&origin("example.com"), image_only)
                .unwrap()
                .formats
                .is_empty()
        );
        assert!(parse_facebook(&origin("www.facebook.com"), image_only).is_err());
    }
    #[test]
    fn tumblr_api_only_uses_the_requested_public_post() {
        let data = json!({"posts":[
            {"id":"234", "video-player":"other"},
            {"id":123, "state":"published", "regular-body":"<video src='https://example.org/movie.mp4'></video>"},
            {"id":"456", "state":"private", "video-player":"private"}
        ]});
        let (_, html) = tumblr_player(&data, "123").unwrap();
        let origin = Url::parse("https://www.tumblr.com/staff/123/demo").unwrap();
        assert_eq!(
            parse_html(&origin, html).unwrap().formats[0].url,
            "https://example.org/movie.mp4"
        );
        assert_eq!(tumblr_player(&data, "234").unwrap().1, "other");
        assert!(tumblr_player(&data, "456").is_none());
        assert!(tumblr_player(&data, "999").is_none());
    }
    #[test]
    fn tumblr_post_uses_caption_instead_of_the_same_author_for_every_file() {
        let url = Url::parse("https://www.tumblr.com/staff/123/demo").unwrap();
        let page = r#"<meta property="og:title" content="@staff"><title>A clip – @staff on Tumblr</title>"#;
        assert_eq!(parse_html(&url, page).unwrap().title, "A clip");
        assert_eq!(
            parse_html(&url, r#"<meta property="og:title" content="@staff">"#)
                .unwrap()
                .title,
            "Tumblr 123"
        );
    }
    #[test]
    fn tumblr_post_excludes_other_posts_from_jsonld_and_npf() {
        let page = r#"<script type="application/ld+json">[{"@type":"VideoObject","mainEntityOfPage":{"@id":"https://www.tumblr.com/staff/123/wanted"},"name":"Wanted","duration":"PT10S","contentUrl":"https://media.example/wanted.mp4"},{"@type":"VideoObject","mainEntityOfPage":{"@id":"https://www.tumblr.com/staff/456/recommended"},"name":"Recommendation","duration":"PT90S","contentUrl":"https://media.example/unrelated.mp4"}]</script><script id="___INITIAL_STATE___" type="application/json">{"posts":[{"idString":"123","content":[{"type":"video","media":{"url":"https://media.example/wanted.mp4"}}]},{"idString":"456","content":[{"type":"video","media":{"url":"https://media.example/unrelated.mp4"}}]}]}</script>"#;
        for address in [
            "https://www.tumblr.com/staff/123/wanted",
            "https://tumblr.com/staff/123/wanted",
            "https://staff.tumblr.com/post/123/wanted",
        ] {
            let media = parse_html(&Url::parse(address).unwrap(), page).unwrap();
            assert_eq!(media.formats.len(), 1);
            assert_eq!(media.formats[0].url, "https://media.example/wanted.mp4");
            assert_eq!(media.title, "Wanted");
            assert_eq!(media.duration, Some(10.0));
        }
        let missing = parse_html(
            &Url::parse("https://www.tumblr.com/staff/789").unwrap(),
            page,
        )
        .unwrap();
        assert!(missing.formats.is_empty());
    }
    #[test]
    fn tumblr_numeric_post_identity_scopes_npf_without_jsonld() {
        let page = r#"<script type="application/json">{"posts":[{"id":123,"content":[{"type":"video","media":{"url":"https://media.example/wanted.mp4"}}]},{"id":456,"content":[{"type":"video","media":{"url":"https://media.example/unrelated.mp4"}}]}]}</script>"#;
        let media = parse_html(
            &Url::parse("https://www.tumblr.com/staff/123").unwrap(),
            page,
        )
        .unwrap();
        assert_eq!(media.formats.len(), 1);
        assert_eq!(media.formats[0].url, "https://media.example/wanted.mp4");
        assert!(tumblr_post_id(&origin("www.tumblr.com")).is_none());
        assert!(
            tumblr_post_id(&Url::parse("https://www.tumblr.com/staff/not-a-post").unwrap())
                .is_none()
        );
        assert!(
            tumblr_post_id(&Url::parse("https://tumblr.com.attacker.example/staff/123").unwrap())
                .is_none()
        );
    }
    #[test]
    fn jsonld_playlist_and_durations() {
        let page = r#"<script type="application/ld+json">{"@type":"ItemList","itemListElement":[{"item":{"url":"https://example.com/video/1","name":"First"}},{"item":{"url":"https://example.com/video/2","name":"Second"}}]}</script>"#;
        let media = parse_html(&origin("example.com"), page).unwrap();
        assert_eq!(media.kind, MediaKind::Playlist);
        assert_eq!(media.entries.len(), 2);
        assert_eq!(duration(&json!("01:02:03")), Some(3723.));
        assert_eq!(duration(&json!("PT2H3M4S")), Some(7384.));
        assert!(!domain("notyoutube.com", "youtube.com"));
    }
}

#[cfg(test)]
mod delivery_tests {
    use super::*;
    #[test]
    fn anonymous_delivery_cookie_requires_https_domain_root_path_and_live_age() {
        let url = Url::parse("https://www.tiktok.com/video/fixture").unwrap();
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::SET_COOKIE,reqwest::header::HeaderValue::from_static("tt_chain_token=fixture-lease; Domain=.tiktok.com; Path=/; Max-Age=600; Secure; HttpOnly"));
        let cookie = issued_cookie(&url, &headers, "tt_chain_token", "tiktok.com").unwrap();
        assert_eq!(cookie.name, "tt_chain_token");
        assert_eq!(cookie.value, "fixture-lease");
        assert_eq!(cookie.domain, ".tiktok.com");
        assert_eq!(cookie.path, "/");
        assert!(cookie.secure);
        assert!(cookie.applies_to(
            &Url::parse("https://v16-webapp-prime.tiktok.com/media/video.mp4").unwrap()
        ));
        assert!(!cookie.applies_to(&Url::parse("https://attacker.example/video.mp4").unwrap()));
        assert!(
            issued_cookie(
                &Url::parse("https://attacker.example/").unwrap(),
                &headers,
                "tt_chain_token",
                "tiktok.com"
            )
            .is_none()
        );
        assert!(
            issued_cookie(
                &Url::parse("http://www.tiktok.com/").unwrap(),
                &headers,
                "tt_chain_token",
                "tiktok.com"
            )
            .is_none()
        );
        headers.insert(
            reqwest::header::SET_COOKIE,
            reqwest::header::HeaderValue::from_static(
                "tt_chain_token=deleted; Domain=.tiktok.com; Path=/; Max-Age=0",
            ),
        );
        assert!(issued_cookie(&url, &headers, "tt_chain_token", "tiktok.com").is_none());
        headers.insert(
            reqwest::header::SET_COOKIE,
            reqwest::header::HeaderValue::from_static(
                "tt_chain_token=fixture-lease; Domain=.tiktok.com; Path=/private",
            ),
        );
        assert!(issued_cookie(&url, &headers, "tt_chain_token", "tiktok.com").is_none());
    }
    #[tokio::test]
    async fn direct_mp4_header_can_span_http_chunks() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/test.mp4", listener.local_addr().unwrap());
        let server = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0; 2048];
            assert!(socket.read(&mut buf).await.unwrap() > 0);
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n\0\0\0\x18\r\n8\r\nftypisom\r\n0\r\n\r\n").await.unwrap();
        };
        let catalog = Catalog::new(None).unwrap();
        let auth = Auth::default();
        let (_, result) = tokio::join!(server, catalog.inspect(&url, &auth));
        assert_eq!(result.unwrap().formats[0].url, url);
    }

    #[tokio::test]
    async fn extensionless_hls_is_detected_by_content_type_or_header() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for mime in ["application/x-mpegURL", "text/plain"] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/stream", listener.local_addr().unwrap());
            let server = async {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0; 2048];
                assert!(socket.read(&mut buf).await.unwrap() > 0);
                let body = "#EXTM3U\n#EXTINF:1,\ntrack.ts\n#EXT-X-ENDLIST\n";
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            };
            let catalog = Catalog::new(None).unwrap();
            let auth = Auth::default();
            let (_, result) = tokio::join!(server, catalog.inspect(&url, &auth));
            let media = result.unwrap();
            assert_eq!(media.formats[0].protocol, crate::Protocol::Hls);
            assert_eq!(media.formats[0].size, None);
        }
    }

    #[tokio::test]
    async fn public_metadata_retries_only_transient_responses_once() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let client = Client::builder().no_proxy().build().unwrap();
        for (status, retry, delay, count) in [
            (502, true, "", 2),
            (503, false, "", 1),
            (403, true, "", 1),
            (503, true, "Retry-After: 90\r\n", 1),
            (429, true, "", 1),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/api", listener.local_addr().unwrap());
            let server = async {
                for _ in 0..count {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut buf = [0; 2048];
                    assert!(socket.read(&mut buf).await.unwrap() > 0);
                    socket.write_all(format!("HTTP/1.1 {status} Test\r\n{delay}Content-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
                }
                drop(listener);
            };
            let (_, response) = tokio::time::timeout(Duration::from_secs(4), async {
                tokio::join!(server, metadata_get(client.get(url), retry))
            })
            .await
            .unwrap();
            assert_eq!(response.unwrap().status().as_u16(), status);
        }
    }

    #[test]
    fn adaptive_urls_never_use_the_manifest_size_as_the_movie_size() {
        for (path, mime, protocol) in [
            (
                "stream",
                "application/x-mpegURL; charset=UTF-8",
                crate::Protocol::Hls,
            ),
            ("index.M3U8", "text/plain", crate::Protocol::Hls),
            (
                "live.MPD",
                "application/octet-stream",
                crate::Protocol::Dash,
            ),
            ("stream", "Application/Dash+XML", crate::Protocol::Dash),
        ] {
            let url = Url::parse(&format!("https://example.org/{path}")).unwrap();
            let media = direct_media(&url, mime, Some(123));
            assert_eq!(media.formats[0].protocol, protocol);
            assert_eq!(media.formats[0].size, None);
        }
        let url = Url::parse("https://example.org/track").unwrap();
        let media = direct_media(&url, "AUDIO/MP4", Some(321));
        assert_eq!(media.kind, MediaKind::Audio);
        assert_eq!(media.formats[0].size, Some(321));
    }

    #[test]
    fn binary_media_sniff_does_not_accept_html_or_webp() {
        assert!(media_signature(b"\0\0\0\x18ftypisom"));
        assert!(media_signature(b"#EXTM3U\n#EXTINF:1"));
        assert!(!media_signature(b"<html>not a video</html>"));
        assert!(!media_signature(b"RIFFxxxxWEBP"));
        assert!(number(&json!("NaN")).is_none());
        assert!(number(&json!(-1)).is_none());
    }
}

fn media_address(origin: &Url, value: &str) -> Result<String> {
    ensure!(!value.trim().is_empty(), "Пустая ссылка медиаресурса");
    let target = origin
        .join(value)
        .map_err(|_| anyhow!("Неверная ссылка медиаресурса"))?;
    Ok(crate::validate_url(target.as_str())?.to_string())
}

impl Catalog {
    async fn bilibili_delivery(&self, response: &mut Value, origin: &Url) -> Result<()> {
        if response["code"].as_i64() != Some(0) {
            return Ok(());
        }
        let root = if response.get("data").is_some() {
            "data"
        } else {
            "result"
        };
        let mut plans = Vec::new();
        for kind in ["video", "audio"] {
            if let Some(items) = response[root]["dash"][kind].as_array() {
                for (index, item) in items.iter().enumerate() {
                    plans.push((
                        format!("/{root}/dash/{kind}/{index}"),
                        bilibili_candidates(item),
                    ));
                }
            }
        }
        ensure!(
            plans.len() <= 256 && plans.iter().all(|(_, candidates)| candidates.len() <= 16),
            "BiliBili вернул слишком много потоков или CDN адресов"
        );
        for batch in plans.chunks(4) {
            let mut tasks = tokio::task::JoinSet::new();
            for (pointer, candidates) in batch {
                let http = self.http.clone();
                let pointer = pointer.clone();
                let candidates = candidates.clone();
                let mut headers = source_headers(origin);
                headers.insert("User-Agent".into(), "VideoDock/0.2".into());
                tasks.spawn(async move {
                    let mut chosen = None;
                    'candidate: for address in candidates {
                        let Ok(mut target) = crate::validate_url(&address) else {
                            continue;
                        };
                        for _ in 0..4 {
                            let mut request = http
                                .get(target.clone())
                                .header("Range", "bytes=0-0")
                                .timeout(Duration::from_secs(7));
                            for (name, value) in &headers {
                                request = request.header(name, value);
                            }
                            let Ok(mut result) = request.send().await else {
                                continue 'candidate;
                            };
                            if result.status().is_redirection() {
                                let Some(next) = result
                                    .headers()
                                    .get(reqwest::header::LOCATION)
                                    .and_then(|value| value.to_str().ok())
                                    .and_then(|value| target.join(value).ok())
                                else {
                                    continue 'candidate;
                                };
                                let Ok(next) = crate::validate_url(next.as_str()) else {
                                    continue 'candidate;
                                };
                                target = next;
                                continue;
                            }
                            if !result.status().is_success() {
                                continue 'candidate;
                            }
                            let content_type = result
                                .headers()
                                .get(reqwest::header::CONTENT_TYPE)
                                .and_then(|value| value.to_str().ok())
                                .unwrap_or_default();
                            if content_type.contains("text/html")
                                || content_type.contains("application/json")
                            {
                                continue 'candidate;
                            }
                            if result
                                .chunk()
                                .await
                                .ok()
                                .flatten()
                                .is_some_and(|chunk| !chunk.is_empty())
                            {
                                chosen = Some(target.to_string());
                                break 'candidate;
                            }
                            continue 'candidate;
                        }
                    }
                    (pointer, chosen)
                });
            }
            while let Some(result) = tasks.join_next().await {
                let (pointer, chosen) =
                    result.map_err(|_| anyhow!("BiliBili: проверка CDN прервана"))?;
                if let Some(item) = response
                    .pointer_mut(&pointer)
                    .and_then(Value::as_object_mut)
                {
                    item.insert(
                        "baseUrl".into(),
                        chosen.map(Value::String).unwrap_or(Value::Null),
                    );
                }
            }
        }
        Ok(())
    }
}
fn bilibili_candidates(item: &Value) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(value) = item
        .get("baseUrl")
        .or_else(|| item.get("base_url"))
        .and_then(Value::as_str)
    {
        urls.push(value.to_owned())
    }
    for key in ["backupUrl", "backup_url"] {
        if let Some(values) = item[key].as_array() {
            for value in values.iter().filter_map(Value::as_str) {
                if !urls.iter().any(|existing| existing == value) {
                    urls.push(value.to_owned())
                }
            }
        }
    }
    urls
}

#[cfg(test)]
mod catalog_network_regressions {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };
    #[tokio::test]
    async fn bilibili_tries_the_provided_backup_after_primary_connection_failure() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!(
            "http://127.0.0.1:{}/backup.mp4",
            listener.local_addr().unwrap().port()
        );
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut headers = [0; 8192];
            let count = stream.read(&mut headers).unwrap();
            let request = String::from_utf8_lossy(&headers[..count]).to_lowercase();
            assert!(request.contains("range: bytes=0-0"));
            assert!(!request.contains("cookie:"));
            stream.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Length: 1\r\nContent-Range: bytes 0-0/100\r\nConnection: close\r\n\r\nx").unwrap();
        });
        let mut payload = json!({"code":0,"data":{"dash":{"video":[{"baseUrl":"http://127.0.0.1:0/unreachable.mp4","backupUrl":[address.clone()]}],"audio":[]}}});
        Catalog::new(None)
            .unwrap()
            .bilibili_delivery(
                &mut payload,
                &Url::parse("https://www.bilibili.com/").unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            payload["data"]["dash"]["video"][0]["baseUrl"].as_str(),
            Some(address.as_str())
        );
        server.join().unwrap();
    }
    #[test]
    fn cookie_http_date_is_respected_and_max_age_takes_precedence() {
        let origin = Url::parse("https://nvapi.nicovideo.jp/").unwrap();
        let mut headers = reqwest::header::HeaderMap::new();
        let future = 4_102_444_800i64;
        let date = time::OffsetDateTime::from_unix_timestamp(future)
            .unwrap()
            .format(&time::format_description::well_known::Rfc2822)
            .unwrap();
        headers.insert(
            reqwest::header::SET_COOKIE,
            reqwest::header::HeaderValue::from_str(&format!(
                "domand_bid=fixture; Domain=.nicovideo.jp; Path=/; Secure; Expires={date}"
            ))
            .unwrap(),
        );
        let cookie = issued_cookie(&origin, &headers, "domand_bid", "nicovideo.jp").unwrap();
        assert_eq!(cookie.expires, Some(future as u64));
        assert!(cookie.secure);
        headers.insert(reqwest::header::SET_COOKIE,reqwest::header::HeaderValue::from_static("domand_bid=fixture; Domain=.nicovideo.jp; Path=/; Expires=Sat, 12 Jun 1993 13:25:19 GMT"));
        assert!(issued_cookie(&origin, &headers, "domand_bid", "nicovideo.jp").is_none());
        headers.insert(reqwest::header::SET_COOKIE,reqwest::header::HeaderValue::from_static("domand_bid=fixture; Domain=.nicovideo.jp; Path=/; Max-Age=600; Expires=Sat, 12 Jun 1993 13:25:19 GMT"));
        assert!(issued_cookie(&origin, &headers, "domand_bid", "nicovideo.jp").is_some());
    }
}

fn twitch_data(data: &Value) -> Result<Value> {
    if let Some(errors) = data["errors"].as_array() {
        ensure!(
            !errors.iter().any(|error| error["message"]
                .as_str()
                .is_some_and(|message| message.to_ascii_lowercase().contains("integrity"))),
            "Twitch ограничил продолжение списка; полный список сейчас недоступен"
        );
        ensure!(
            errors.is_empty(),
            "Twitch изменил публичную схему API или отказал в доступе"
        );
    } else {
        ensure!(
            data.get("errors").is_none_or(Value::is_null),
            "Twitch вернул нераспознанную ошибку API"
        );
    }
    ensure!(data["data"].is_object(), "Twitch не вернул данные");
    Ok(data["data"].clone())
}

#[cfg(test)]
mod pagination_errors {
    use super::*;
    #[test]
    fn twitch_integrity_failure_never_becomes_a_successful_partial_list() {
        let response = json!({"data":{"user":{"videos":{"edges":[{"node":{"id":"fixture"}}]}}},"errors":[{"message":"failed integrity check"}]});
        let error = twitch_data(&response).unwrap_err().to_string();
        assert!(error.contains("полный список сейчас недоступен"));
        assert!(twitch_data(&json!({"errors":[],"data":{"video":{"id":"fixture"}}})).is_ok());
    }
}

#[cfg(test)]
mod facebook_selection {
    use super::*;
    #[test]
    fn public_embed_selects_only_requested_video_and_keeps_geometry() {
        let html = r#"<script>require("VideoConfig").handle({"videoData":[{"video_id":"123","sd_src":"https://media.example/wanted-sd.mp4?a=1&signature=fixture","hd_src":"https://media.example/wanted-hd.mp4","original_height":1080,"original_width":1080},{"video_id":"456","hd_src":"https://media.example/unrelated.mp4"}]});</script>"#;
        let target = Url::parse("https://www.facebook.com/watch/?v=123").unwrap();
        let media = parse_facebook(&target, html).unwrap();
        assert_eq!(media.formats.len(), 2);
        assert!(
            media
                .formats
                .iter()
                .all(|stream| stream.url.contains("wanted-"))
        );
        let hd = media
            .formats
            .iter()
            .find(|stream| stream.id == "hd_src")
            .unwrap();
        assert_eq!((hd.width, hd.height), (Some(1080), Some(1080)));
        let sd = media
            .formats
            .iter()
            .find(|stream| stream.id == "sd_src")
            .unwrap();
        assert!(sd.url.contains("&signature=fixture"));
        assert!(
            parse_facebook(
                &Url::parse("https://www.facebook.com/watch/?v=789").unwrap(),
                html
            )
            .is_err()
        );
    }
    #[test]
    fn unrelated_recommended_videos_are_not_formats_of_requested_video() {
        let html = r#"<meta property="og:title" content="Requested"><script type="application/json">{"videos":[{"id":"123","browser_native_hd_url":"https://media.example/wanted.mp4?a=1&signature=fixture"},{"id":"456","browser_native_hd_url":"https://media.example/unrelated.mp4"}]}</script>"#;
        let media = parse_facebook(
            &Url::parse("https://www.facebook.com/watch/?v=123").unwrap(),
            html,
        )
        .unwrap();
        assert_eq!(media.formats.len(), 1);
        assert!(media.formats[0].url.contains("wanted.mp4"));
        assert!(
            Url::parse(&media.formats[0].url)
                .unwrap()
                .query_pairs()
                .any(|(key, _)| key == "signature")
        );
        assert!(
            parse_facebook(&Url::parse("https://www.facebook.com/page").unwrap(), html).is_err()
        );
    }
}
