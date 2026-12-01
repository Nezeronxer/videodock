use videodock_media::{Auth, MediaKind, Protocol, catalog::Catalog};

#[tokio::test]
#[ignore = "public Wikidata and Wikimedia Commons metadata"]
async fn commons_ogv_film_resolves_from_kinopoisk() {
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let media = catalog
        .inspect("https://www.kinopoisk.ru/film/91183/", &Auth::default())
        .await
        .unwrap();
    assert!(media.title.contains("Wikimedia Commons"));
    assert_eq!(media.formats[0].ext, "ogv");
    assert_eq!(media.formats[0].size, Some(322_864_612));
    assert!(media.formats[0].has_video());
    assert!(media.formats[0].has_audio());
}

#[tokio::test]
#[ignore = "public Wikidata and Wikimedia Commons metadata"]
async fn another_commons_ogv_film_resolves_from_kinopoisk() {
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let media = catalog
        .inspect("https://www.kinopoisk.ru/film/32297/", &Auth::default())
        .await
        .unwrap();
    assert!(media.title.contains("Wikimedia Commons"));
    assert!(media.title.contains("Silent Command"));
    assert_eq!(media.formats[0].ext, "ogv");
    assert!(media.formats[0].has_video());
}

#[tokio::test]
#[ignore = "public Wikidata and Wikimedia Commons metadata"]
async fn further_commons_ogv_films_resolve_from_kinopoisk() {
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    for (id, size) in [
        ("8259", 343_176_185),
        ("43044", 3_560_767_990),
    ] {
        let media = catalog
            .inspect(&format!("https://www.kinopoisk.ru/film/{id}/"), &Auth::default())
            .await
            .unwrap_or_else(|error| panic!("{id}: {error:#}"));
        assert!(media.title.contains("Wikimedia Commons"), "{id}");
        assert_eq!(media.formats[0].ext, "ogv", "{id}");
        assert_eq!(media.formats[0].size, Some(size), "{id}");
        assert!(media.formats[0].has_video() && media.formats[0].has_audio(), "{id}");
    }
}

#[tokio::test]
#[ignore = "public Wikidata, TMDb and Wikimedia Commons metadata"]
async fn commons_ogv_film_with_unconfirmed_duration_is_not_accepted() {
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let error = catalog
        .inspect("https://www.kinopoisk.ru/film/90268/", &Auth::default())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("не найдена проверенная открытая полная копия"));
}

#[tokio::test]
#[ignore = "public Wikidata, TMDb and Wikimedia Commons metadata"]
async fn commons_film_with_missing_wikidata_duration() {
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let media = catalog
        .inspect("https://www.kinopoisk.ru/film/79698/", &Auth::default())
        .await
        .unwrap();
    assert!(media.title.contains("O Jovem Tataravô"));
    assert!(media.title.contains("Wikimedia Commons"));
    assert!(media.duration.is_some_and(|duration| (duration - 4620.0).abs() < 1.0));
    assert_eq!(media.formats[0].size, Some(266_216_283));
}

#[tokio::test]
#[ignore = "public Wikidata, TMDb and Wikimedia Commons metadata"]
async fn commons_film_with_conflicting_wikidata_duration() {
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let media = catalog
        .inspect("https://www.kinopoisk.ru/film/15467/", &Auth::default())
        .await
        .unwrap();
    assert!(media.title.contains("Wikimedia Commons"));
    assert!(media.duration.is_some_and(|duration| (duration - 6720.0).abs() < 60.0));
    assert_eq!(media.formats[0].size, Some(1_078_516_141));
}

#[tokio::test]
#[ignore = "public Wikidata and Internet Archive metadata"]
async fn sita_sings_the_blues_resolves_from_both_catalogs() {
    let catalog = Catalog::new(None).unwrap();
    for url in [
        "https://www.netflix.com/title/70113539",
        "https://www.kinopoisk.ru/film/407867/",
    ] {
        let media = catalog.inspect(url, &Auth::default()).await.unwrap();
        assert!(media.title.contains("Internet Archive"));
        assert!(media.duration.is_some_and(|duration| (duration - 4920.0).abs() < 1.0));
        assert!(media.formats.iter().any(|format| format.url.contains("Sita_Sings_the_Blues")));
    }
}

#[tokio::test]
#[ignore = "public Wikidata and YouTube metadata"]
async fn director_genitive_film_resolves_from_both_catalogs() {
    if let Some(worker) = std::env::var_os("VIDEODOCK_TEST_PROOF_WORKER") {
        videodock_media::youtube::register_proof_worker(worker.into()).unwrap();
    }
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    for url in [
        "https://www.netflix.com/title/70008542",
        "https://www.kinopoisk.ru/film/42667/",
    ] {
        let media = catalog.inspect(url, &Auth::default()).await.unwrap();
        assert_eq!(media.id, "SbJukagA0lg");
        assert_eq!(media.channel_id, "UCEK3tT7DcfWGWJpNEDBdWog");
        assert!(media.duration.is_some_and(|duration| (duration - 5726.0).abs() < 10.0));
        assert!(!media.formats.is_empty());
    }
}

#[tokio::test]
#[ignore = "public Wikidata and Internet Archive metadata"]
async fn short_film_resolves_from_kinopoisk() {
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let media = catalog
        .inspect("https://www.kinopoisk.ru/film/183168/", &Auth::default())
        .await
        .unwrap();
    assert!(media.title.contains("Sing a Song of Six Pants"));
    assert!(media.title.contains("Internet Archive"));
    assert_eq!(media.duration, Some(1020.0));
    assert!(!media.formats.is_empty());
}

#[tokio::test]
#[ignore = "public Wikidata and Wikimedia Commons metadata"]
async fn commons_film_without_role_resolves_from_kinopoisk() {
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let media = catalog
        .inspect("https://www.kinopoisk.ru/film/43326/", &Auth::default())
        .await
        .unwrap();
    assert!(media.title.contains("Prostitute"));
    assert!(media.title.contains("Wikimedia Commons"));
    assert_eq!(media.duration, Some(4620.0));
    assert_eq!(media.formats.len(), 1);
    assert_eq!(media.formats[0].size, Some(346333486));
}

#[tokio::test]
#[ignore = "public Wikidata and Internet Archive metadata"]
async fn share_alike_film_resolves_from_kinopoisk() {
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let media = catalog
        .inspect("https://www.kinopoisk.ru/film/1363100/", &Auth::default())
        .await
        .unwrap();
    assert!(media.title.contains("Overwinter"));
    assert!(media.title.contains("CC BY-SA 4.0"));
    assert!(media.title.contains("Ева-Катерина Махова"));
    assert!(media.description.contains("CC BY-SA 4.0"));
    assert!(media.description.contains("Ева-Катерина Махова"));
    assert!(!media.formats.is_empty());
}

#[tokio::test]
#[ignore = "public Wikidata and Internet Archive metadata"]
async fn film_duration_in_seconds_resolves_from_both_catalogs() {
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    for url in [
        "https://www.netflix.com/title/70233161",
        "https://www.kinopoisk.ru/film/12085/",
    ] {
        let media = catalog.inspect(url, &Auth::default()).await.unwrap();
        assert!(media.title.contains("Fear and Desire"));
        assert!(media.title.contains("Internet Archive"));
        assert_eq!(media.duration, Some(3646.0));
        assert!(!media.formats.is_empty());
    }
}

#[tokio::test]
#[ignore = "public Wikidata and Internet Archive metadata"]
async fn animated_film_subclass_resolves_from_both_catalogs() {
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    for url in [
        "https://www.netflix.com/title/70114403",
        "https://www.kinopoisk.ru/film/81398/",
    ] {
        let media = catalog.inspect(url, &Auth::default()).await.unwrap();
        assert!(media.title.contains("Gulliver"));
        assert!(media.title.contains("Internet Archive"));
        assert_eq!(media.duration, Some(4440.0));
        assert!(!media.formats.is_empty());
    }
}

#[tokio::test]
#[ignore = "public TikTok metadata"]
async fn tiktok_public_download_variant_probe() {
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let media = catalog
        .inspect(
            "https://www.tiktok.com/@tiktok/video/7106594312292453675",
            &Auth::default(),
        )
        .await
        .unwrap();
    println!(
        "TikTok duration={:?} format_ids={:?}",
        media.duration,
        media.formats.iter().map(|f| &f.id).collect::<Vec<_>>()
    );
    assert!(media.formats.iter().any(|f| f.id == "downloadAddr"));
}

#[tokio::test]
#[ignore = "public YouTube, Wikidata and distributor metadata"]
async fn distributor_full_film_resolves_from_both_catalogs() {
    if let Some(worker) = std::env::var_os("VIDEODOCK_TEST_PROOF_WORKER") {
        videodock_media::youtube::register_proof_worker(worker.into()).unwrap();
    }
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    for url in [
        "https://www.netflix.com/title/80184131",
        "https://www.kinopoisk.ru/film/1044407/",
    ] {
        let media = catalog.inspect(url, &Auth::default()).await.unwrap();
        assert!(media.title.contains("LA 92"));
        assert!(media.title.contains("YouTube"));
        assert_eq!(media.channel_id, "UCpVm7bg6pXKo1Pr6k5kxG9A");
        assert!(
            media
                .duration
                .is_some_and(|duration| (duration - 6840.0).abs() < 137.0)
        );
        assert!(!media.formats.is_empty());
    }
}

#[tokio::test]
#[ignore = "public YouTube without authentication"]
async fn distributor_youtube_direct_probe() {
    if let Some(worker) = std::env::var_os("VIDEODOCK_TEST_PROOF_WORKER") {
        videodock_media::youtube::register_proof_worker(worker.into()).unwrap();
    }
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let media = catalog
        .inspect(
            "https://www.youtube.com/watch?v=uaotkHlHJwo",
            &Auth::default(),
        )
        .await
        .unwrap();
    assert_eq!(media.channel_id, "UCpVm7bg6pXKo1Pr6k5kxG9A");
    assert!(
        media
            .duration
            .is_some_and(|duration| (duration - 6840.0).abs() < 137.0)
    );
    assert!(!media.formats.is_empty());
}

#[tokio::test]
#[ignore = "public Wikidata and YouTube metadata"]
async fn distributor_unlabelled_full_film_resolves_from_both_catalogs() {
    if let Some(worker) = std::env::var_os("VIDEODOCK_TEST_PROOF_WORKER") {
        videodock_media::youtube::register_proof_worker(worker.into()).unwrap();
    }
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    for url in [
        "https://www.netflix.com/title/60023112",
        "https://www.kinopoisk.ru/film/7724/",
    ] {
        let media = catalog.inspect(url, &Auth::default()).await.unwrap();
        assert!(media.title.contains("The Cranes Are Flying"));
        assert_eq!(media.id, "2OccZQmxKac");
        assert_eq!(media.channel_id, "UCEK3tT7DcfWGWJpNEDBdWog");
        assert!(
            media
                .duration
                .is_some_and(|duration| (duration - 5551.0).abs() < 112.0)
        );
        assert!(!media.formats.is_empty());
    }
}

#[tokio::test]
#[ignore = "public Wikidata and YouTube metadata"]
async fn white_sun_resolves_from_both_catalogs() {
    if let Some(worker) = std::env::var_os("VIDEODOCK_TEST_PROOF_WORKER") {
        videodock_media::youtube::register_proof_worker(worker.into()).unwrap();
    }
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let direct = catalog
        .inspect(
            "https://www.youtube.com/watch?v=GqnqFhc9aho",
            &Auth::default(),
        )
        .await
        .unwrap();
    assert_eq!(direct.channel_id, "UCEK3tT7DcfWGWJpNEDBdWog");
    assert!(!direct.formats.is_empty());
    for url in [
        "https://www.netflix.com/title/60033362",
        "https://www.kinopoisk.ru/film/46066/",
    ] {
        let media = catalog.inspect(url, &Auth::default()).await.unwrap();
        assert_eq!(media.id, "GqnqFhc9aho");
        assert_eq!(media.channel_id, "UCEK3tT7DcfWGWJpNEDBdWog");
        assert!(
            media
                .duration
                .is_some_and(|duration| (duration - 4821.0).abs() < 100.0)
        );
        assert!(!media.formats.is_empty());
    }
}

#[tokio::test]
#[ignore = "public Wikidata and YouTube metadata"]
async fn discovered_film_resolves_from_both_catalogs() {
    if let Some(worker) = std::env::var_os("VIDEODOCK_TEST_PROOF_WORKER") {
        videodock_media::youtube::register_proof_worker(worker.into()).unwrap();
    }
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    for url in [
        "https://www.netflix.com/title/60026831",
        "https://www.kinopoisk.ru/film/43498/",
    ] {
        let media = catalog.inspect(url, &Auth::default()).await.unwrap();
        assert_eq!(media.kind, MediaKind::Playlist);
        assert_eq!(
            media
                .entries
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            ["Y5YutODgC0k", "x5QdY1HWok0"]
        );
    }
}

#[tokio::test]
#[ignore = "public Wikidata and YouTube metadata"]
async fn discovered_single_video_film_resolves_from_kinopoisk() {
    if let Some(worker) = std::env::var_os("VIDEODOCK_TEST_PROOF_WORKER") {
        videodock_media::youtube::register_proof_worker(worker.into()).unwrap();
    }
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let media = catalog
        .inspect("https://www.kinopoisk.ru/film/46645/", &Auth::default())
        .await
        .unwrap();
    assert_eq!(media.id, "pGtg5u9G53o");
    assert_eq!(media.channel_id, "UCEK3tT7DcfWGWJpNEDBdWog");
    assert!(media.duration.is_some_and(|duration| (duration - 5327.0).abs() < 10.0));
    assert!(!media.formats.is_empty());
}

#[tokio::test]
#[ignore = "public Wikidata and YouTube metadata"]
async fn linked_film_without_channel_qualifier_resolves_from_kinopoisk() {
    if let Some(worker) = std::env::var_os("VIDEODOCK_TEST_PROOF_WORKER") {
        videodock_media::youtube::register_proof_worker(worker.into()).unwrap();
    }
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let media = catalog
        .inspect("https://www.kinopoisk.ru/film/7660/", &Auth::default())
        .await
        .unwrap();
    assert_eq!(media.id, "pgCGGSKPia0");
    assert_eq!(media.channel_id, "UCEK3tT7DcfWGWJpNEDBdWog");
    assert!(media.duration.is_some_and(|duration| (duration - 5779.0).abs() < 120.0));
    assert!(!media.formats.is_empty());
}

#[tokio::test]
#[ignore = "public Wikidata and YouTube metadata"]
async fn unavailable_linked_video_falls_back_to_available_producer_copy() {
    if let Some(worker) = std::env::var_os("VIDEODOCK_TEST_PROOF_WORKER") {
        videodock_media::youtube::register_proof_worker(worker.into()).unwrap();
    }
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let media = catalog
        .inspect("https://www.kinopoisk.ru/film/45275/", &Auth::default())
        .await
        .unwrap();
    assert_eq!(media.id, "2ieiLy_HrHA");
    assert_eq!(media.channel_id, "UCEK3tT7DcfWGWJpNEDBdWog");
    assert!(media.duration.is_some_and(|duration| (duration - 6408.0).abs() < 130.0));
    assert!(!media.formats.is_empty());
}

#[tokio::test]
#[ignore = "public Wikidata and YouTube metadata"]
async fn distributor_multiple_editions_resolve_without_mixing() {
    if let Some(worker) = std::env::var_os("VIDEODOCK_TEST_PROOF_WORKER") {
        videodock_media::youtube::register_proof_worker(worker.into()).unwrap();
    }
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let media = catalog
        .inspect("https://www.kinopoisk.ru/film/46047/", &Auth::default())
        .await
        .unwrap();
    assert_eq!(media.kind, MediaKind::Playlist);
    assert_eq!(
        media
            .entries
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        ["9UGcyweYo2w", "MbruWic6JzA"]
    );
}

#[tokio::test]
#[ignore = "public Wikidata and YouTube metadata"]
async fn distributor_four_part_film_resolves_in_order() {
    if let Some(worker) = std::env::var_os("VIDEODOCK_TEST_PROOF_WORKER") {
        videodock_media::youtube::register_proof_worker(worker.into()).unwrap();
    }
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let media = catalog
        .inspect("https://www.kinopoisk.ru/film/81482/", &Auth::default())
        .await
        .unwrap();
    assert_eq!(media.kind, MediaKind::Playlist);
    assert_eq!(
        media
            .entries
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        ["UsmBFet9SQU", "QeHEIxpHuiY", "46PS3Lb9C00", "BE2eWF25HtY"]
    );
}

#[tokio::test]
#[ignore = "public Wikidata and YouTube metadata"]
async fn distributor_two_part_film_resolves_in_order() {
    if let Some(worker) = std::env::var_os("VIDEODOCK_TEST_PROOF_WORKER") {
        videodock_media::youtube::register_proof_worker(worker.into()).unwrap();
    }
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    for url in [
        "https://www.netflix.com/title/60035718",
        "https://www.kinopoisk.ru/film/46708/",
    ] {
        let media = catalog.inspect(url, &Auth::default()).await.unwrap();
        assert_eq!(media.kind, MediaKind::Playlist);
        assert!(media.title.contains("Moscow Does Not Believe in Tears"));
        assert_eq!(
            media
                .entries
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            ["X7GuhjGZ-xs", "uUVd9j543s8"]
        );
    }
}

#[tokio::test]
#[ignore = "public Wikidata and Wikimedia Commons metadata"]
async fn commons_full_film_resolves_from_both_catalogs() {
    let catalog = Catalog::new(None).unwrap();
    for url in [
        "https://www.netflix.com/title/17512136",
        "https://www.kinopoisk.ru/film/7338/",
    ] {
        let media = catalog.inspect(url, &Auth::default()).await.unwrap();
        assert!(media.title.contains("Dementia 13"));
        assert!(media.formats.iter().any(|format| {
            format.url.starts_with("https://upload.wikimedia.org/")
                && format.size.is_some_and(|size| size > 100_000_000)
        }));
    }
}

#[tokio::test]
#[ignore = "public Wikidata and open film metadata"]
async fn his_girl_friday_resolves_from_both_catalogs() {
    let catalog = Catalog::new(None).unwrap();
    for url in [
        "https://www.netflix.com/title/60003729",
        "https://www.kinopoisk.ru/film/470/",
    ] {
        let media = catalog.inspect(url, &Auth::default()).await.unwrap();
        assert!(media.title.contains("His Girl Friday"));
        assert!(media.duration.is_some_and(|seconds| seconds > 5000.0));
        assert!(media.formats.iter().any(|format| {
            (format.url.starts_with("https://upload.wikimedia.org/")
                || format.url.starts_with("https://archive.org/download/"))
                && format.size.is_some_and(|size| size > 100_000_000)
        }));
    }
}

#[tokio::test]
#[ignore = "public Commons media HTTP request"]
async fn commons_film_serves_video_bytes() {
    public_sample("Commons", "https://www.netflix.com/title/17512136").await;
}

#[tokio::test]
#[ignore = "public Wikidata and Internet Archive metadata"]
async fn netflix_and_kinopoisk_resolve_same_public_domain_film() {
    let catalog = Catalog::new(None).unwrap();
    for url in [
        "https://www.netflix.com/title/17017662",
        "https://www.kinopoisk.ru/film/8370/",
    ] {
        let media = catalog.inspect(url, &Auth::default()).await.unwrap();
        assert!(media.title.to_lowercase().contains("living dead"));
        assert!(media.duration.is_some_and(|seconds| seconds > 5000.0));
        assert!(media.formats.iter().any(|format| {
            format.url.starts_with("https://archive.org/download/")
                && format.size.is_some_and(|size| size > 100_000_000)
        }));
    }
    assert!(
        catalog
            .inspect("https://www.netflix.com/title/80057281", &Auth::default())
            .await
            .is_err(),
        "a series must not silently resolve to its trailer"
    );
}

#[tokio::test]
#[ignore = "public Wikidata and Internet Archive metadata"]
async fn another_film_resolves_from_both_platforms() {
    let catalog = Catalog::new(None).unwrap();
    for url in [
        "https://www.netflix.com/title/70026187",
        "https://www.kinopoisk.ru/film/26727/",
    ] {
        let media = catalog.inspect(url, &Auth::default()).await.unwrap();
        assert!(media.title.contains("Shriek in the Night"));
        assert!(media.duration.is_some_and(|seconds| seconds == 3960.0));
        assert!(
            media
                .formats
                .iter()
                .any(|format| format.size.is_some_and(|size| size > 200_000_000))
        );
    }
}

#[tokio::test]
async fn movie_catalog_rejects_non_movie_links_before_network() {
    let catalog = Catalog::new(None).unwrap();
    for url in [
        "https://www.netflix.com/title/not-a-number",
        "https://www.netflix.com/browse",
        "https://www.kinopoisk.ru/film/",
        "https://www.kinopoisk.ru/series/915196/",
    ] {
        assert!(catalog.inspect(url, &Auth::default()).await.is_err());
    }
}

async fn public_sample(service: &str, address: &str) {
    let catalog = Catalog::new(None).unwrap();
    let media = catalog
        .inspect(address, &Auth::default())
        .await
        .unwrap_or_else(|error| panic!("{service}: inspect failed: {error}"));
    assert!(
        !media.title.is_empty() && !media.formats.is_empty(),
        "{service}: missing title/formats"
    );
    let stream = media
        .formats
        .iter()
        .find(|format| format.protocol == Protocol::Http)
        .unwrap_or(&media.formats[0]);
    let first = url::Url::parse(&stream.url).unwrap();
    let mut current = first.clone();
    let mut content = None;
    for _ in 0..6 {
        let headers = videodock_media::request_headers(
            &stream.headers,
            &stream.url,
            current.as_str(),
            &stream.cookies,
        )
        .unwrap();
        let mut request = catalog
            .client()
            .get(current.clone())
            .header("Range", "bytes=0-65535");
        for (name, value) in &headers {
            if !name.eq_ignore_ascii_case("range") {
                request = request.header(name, value);
            }
        }
        let mut response = request
            .send()
            .await
            .unwrap_or_else(|_| panic!("{service}: media HTTP transport failed"));
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get("location")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_else(|| panic!("{service}: empty redirect"));
            current = current.join(location).unwrap();
            continue;
        }
        assert!(
            response.status().is_success(),
            "{service}: media HTTP{}",
            response.status().as_u16()
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .unwrap_or_else(|_| panic!("{service}: media body failed"))
        {
            let remaining = 65536usize.saturating_sub(bytes.len());
            bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
            if bytes.len() >= 65536 {
                break;
            }
        }
        content = Some(bytes);
        break;
    }
    let bytes = content.unwrap_or_else(|| panic!("{service}: redirect loop"));
    assert!(bytes.len() > 32, "{service}: empty body");
    match stream.protocol {
        Protocol::Hls => assert!(
            String::from_utf8_lossy(&bytes)
                .trim_start_matches('\u{feff}')
                .starts_with("#EXTM3U"),
            "{service}: expected HLS"
        ),
        Protocol::Dash => assert!(
            String::from_utf8_lossy(&bytes).contains("<MPD"),
            "{service}: expected MPD"
        ),
        Protocol::Sabr => assert!(stream.sabr.is_some()),
        Protocol::Http => assert!(
            bytes
                .windows(4)
                .any(|value| value == b"ftyp" || value == b"styp")
                || bytes.starts_with(b"OggS")
                || bytes.starts_with(b"ID3")
                || bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]),
            "{service}: body has no recognizable media container"
        ),
    }
    println!(
        "{service}: formats={} subtitles={} sample_bytes={} protocol={:?}",
        media.formats.len(),
        media.subtitles.len(),
        bytes.len(),
        stream.protocol
    );
}
macro_rules! sample {
    ($name:ident,$service:literal,$url:literal) => {
        #[tokio::test]
        #[ignore = "public provider metadata and limited media HTTP requests"]
        async fn $name() {
            public_sample($service, $url).await;
        }
    };
}
sample!(vimeo, "Vimeo", "https://vimeo.com/76979871");
sample!(
    dailymotion,
    "Dailymotion",
    "https://www.dailymotion.com/video/x84sh87"
);
sample!(
    soundcloud,
    "SoundCloud",
    "https://soundcloud.com/forss/flickermood"
);
sample!(twitch, "Twitch", "https://www.twitch.tv/videos/2915087502");
sample!(
    bilibili,
    "BiliBili",
    "https://www.bilibili.com/video/BV1xx411c7mD"
);
sample!(rumble, "Rumble", "https://rumble.com/embed/v5hzoa5/");
sample!(niconico, "NicoVideo", "https://www.nicovideo.jp/watch/sm9");
sample!(
    flickr,
    "Flickr",
    "https://www.flickr.com/photos/24354425@N03/55620471687"
);
sample!(
    bitchute,
    "BitChute",
    "https://www.bitchute.com/video/aF9jQK57yx0B"
);
sample!(
    tiktok,
    "TikTok",
    "https://www.tiktok.com/@tiktok/video/7106594312292453675"
);

#[tokio::test]
#[ignore = "checks live TikTok metadata on the current network route"]
async fn tiktok_reported_region_restriction() {
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let result = Catalog::new(proxy.as_deref())
        .unwrap()
        .inspect(
            "https://www.tiktok.com/@kaito.tsukiyama/video/7712781929002634502?is_from_webapp=1&sender_device=pc",
            &Auth::default(),
        )
        .await;
    match result {
        Ok(media) => {
            assert_eq!(media.id, "7712781929002634502");
            assert!(!media.formats.is_empty());
            println!("TikTok: video formats available on this route");
        }
        Err(error) => {
            assert_eq!(
                error.to_string(),
                "TikTok ограничил просмотр этого видео в регионе вашего подключения"
            );
            println!("TikTok: region restriction recognized on this route");
        }
    }
}
