//! Opt-in complete public downloads; no credentials and no signed URLs in output.
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;
use videodock_core::{
    pipeline::{self, Options},
    transfer::Limiter,
};
use videodock_media::{Auth, Selection, catalog::Catalog};

#[tokio::test]
#[ignore = "requires a local HTTP server serving the TikTok outro QA media"]
async fn tiktok_outro_preserves_content_and_audio() {
    use videodock_media::{Format, Media, Protocol};
    let base = std::env::var("VIDEODOCK_TEST_TIKTOK_FIXTURES").unwrap();
    let temporary = tempfile::tempdir().unwrap();
    let output_dir = std::env::var_os("VIDEODOCK_TEST_OUTPUT_DIR")
        .map(std::path::PathBuf::from).unwrap_or_else(|| temporary.path().to_owned());
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for (file, end) in [
        ("outro-positive/sample-1.mp4", 24.700),
        ("outro-positive/sample-2.mp4", 16.400),
        ("outro-positive/sample-3.mp4", 13.033),
        ("outro-positive/sample-4.mp4", 9.633),
        ("outro-positive/sample-5.mp4", 15.400),
        ("outro-positive/sample-6.mp4", 19.100),
        ("outro-positive/sample-7.mp4", 28.766667),
        ("outro-positive/sample-8.mp4", 10.010),
        ("outro-check-2026-11-27/TikTok.mp4", 24.402),
        ("media/TikTok-adaptive-audio.mp4", 148.886),
        ("media/TikTok-reported-kitashura.mp4", 32.251),
        ("media/TikTok-reported-shintaro.mp4", 20.250),
    ] {
        let format = Format { id: "source".into(), url: format!("{base}/{file}"),
            protocol: Protocol::Http, ext: "mp4".into(), height: Some(720),
            video_codec: Some("video".into()), audio_codec: Some("aac".into()), ..Format::default() };
        let media = Media { title: file.replace('/', "-"), url: "https://www.tiktok.com/@fixture/video/1".into(),
            formats: vec![format], ..Media::default() };
        let stage = tempfile::tempdir().unwrap();
        let output = pipeline::run(media, client.clone(), Options { selection: Selection::default(),
            output_dir: output_dir.clone(), filename: None, tags: false,
            skip_duplicates: false, embed_subtitles: false }, stage.path().to_owned(),
            CancellationToken::new(), Arc::new(Limiter::new(0)), Arc::new(|_| {})).await.unwrap();
        let duration: f64 = output.info["format"]["duration"].as_str().unwrap().parse().unwrap();
        assert!((duration - end).abs() < 0.075, "{file}: expected {end}, got {duration}");
        let decoded = tokio::process::Command::new("ffmpeg").args(["-v","error","-xerror","-i"])
            .arg(&output.path).args(["-map","0:v:0","-map","0:a:0","-f","null","-"])
            .output().await.unwrap();
        assert!(decoded.status.success() && decoded.stderr.is_empty(), "{file}: {}",
            String::from_utf8_lossy(&decoded.stderr));
        if file.starts_with("outro-positive/") {
            let source = last_test_frame(&format!("{base}/{file}"),
                &format!("between(t\\,{:.6}\\,{:.6})", end - 0.3, end - 0.001)).await;
            let saved = last_test_frame(output.path.to_str().unwrap(),
                &format!("gte(t\\,{:.6})", end - 0.3)).await;
            let delta: usize = source.iter().zip(&saved).map(|(a,b)| a.abs_diff(*b) as usize).sum();
            assert!(delta < source.len()*3, "{file}: last saved frame differs from last content frame");
        }
        println!("{file}: {duration:.3}s");
    }
}

async fn last_test_frame(input: &str, select: &str) -> Vec<u8> {
    const SIZE: usize = 64 * 64 * 3;
    let decoded = tokio::process::Command::new("ffmpeg")
        .args(["-nostdin","-v","error","-i",input,"-map","0:v:0","-vf"])
        .arg(format!("select={select},scale=64:64:flags=area"))
        .args(["-fps_mode","passthrough","-pix_fmt","rgb24","-f","rawvideo","-"])
        .output().await.unwrap();
    assert!(decoded.status.success() && decoded.stdout.len() >= SIZE);
    decoded.stdout[decoded.stdout.len()-SIZE..].to_vec()
}

async fn full_sample(service: &str, address: &str, audio: bool) {
    if service == "YouTubeOpenFilm"
        && let Some(worker) = std::env::var_os("VIDEODOCK_TEST_PROOF_WORKER")
    {
        videodock_media::youtube::register_proof_worker(worker.into()).unwrap();
    }
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let started = Instant::now();
    let media = tokio::time::timeout(
        Duration::from_secs(90),
        catalog.inspect(address, &Auth::default()),
    )
    .await
    .expect("metadata deadline")
    .unwrap_or_else(|error| {
        let message = error.to_string();
        let safe = if message.contains("http") {
            "metadata transport error"
        } else {
            &message
        };
        panic!("{service}: metadata failed: {safe}")
    });
    let metadata_seconds = started.elapsed().as_secs_f64();
    if service == "Facebook" {
        assert_ne!(
            media.title, media.id,
            "public embed lost the watch-page title"
        );
    }
    let expected_duration = media.duration;
    println!(
        "{service}: metadata_seconds={metadata_seconds:.3} duration={expected_duration:?} formats={}",
        media.formats.len()
    );
    let temp = tempfile::tempdir().unwrap();
    let started = Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(
            if matches!(
                service,
                "NetflixOpenFilm" | "CommonsOpenFilm" | "YouTubeOpenFilm"
            ) {
                10800
            } else {
                600
            },
        ),
        pipeline::run(
            media,
            catalog.client(),
            Options {
                selection: Selection {
                    media_type: if audio { "audio" } else { "video" }.into(),
                    container: if audio { "m4a" } else { "mp4" }.into(),
                    quality: if matches!(service, "NetflixOpenFilm" | "YouTubeOpenFilm" | "CommonsCredit") {
                        240
                    } else if service.starts_with("TikTok") {
                        0
                    } else {
                        1080
                    },
                    format_id: (service == "TikTokDownloadVariant").then(|| "downloadAddr".into()),
                    ..Default::default()
                },
                output_dir: std::env::var_os("VIDEODOCK_TEST_OUTPUT_DIR")
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| temp.path().join("output")),
                filename: Some(service.into()),
                embed_subtitles: false,
                tags: false,
                skip_duplicates: false,
            },
            std::env::var_os("VIDEODOCK_TEST_STAGING_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| temp.path().join("staging")),
            CancellationToken::new(),
            Arc::new(Limiter::new(0)),
            Arc::new(|_| {}),
        ),
    )
    .await
    .expect("complete download deadline")
    .unwrap_or_else(|error| {
        let message = error.to_string();
        let safe = if message.contains("http")
            || message.contains("token")
            || message.contains("signature")
        {
            "transport error (URL omitted)"
        } else {
            &message
        };
        panic!("{service}: pipeline failed: {safe}")
    });
    let download_seconds = started.elapsed().as_secs_f64();
    let info = pipeline::probe(&result.path).await.unwrap();
    if service == "CommonsCredit" {
        let tags = tokio::process::Command::new("ffprobe")
            .args(["-v", "error", "-show_entries", "format_tags=comment", "-of", "json"])
            .arg(&result.path).output().await.unwrap();
        assert!(tags.status.success());
        let tags: serde_json::Value = serde_json::from_slice(&tags.stdout).unwrap();
        let credit = tags["format"]["tags"]["comment"].as_str().unwrap();
        assert!(credit.contains("Blender Foundation") && credit.contains("creativecommons.org/licenses/by/3.0/"));
        assert!(credit.contains("commons.wikimedia.org/wiki/File:"));
        assert!(info["streams"].as_array().unwrap().iter().any(|s| s["height"] == 240));
    }
    let streams = info["streams"].as_array().unwrap();
    assert!(
        streams.iter().any(|stream| stream["codec_type"] == "audio"),
        "{service}: missing audio"
    );
    if !audio {
        assert!(
            streams.iter().any(|stream| stream["codec_type"] == "video"),
            "{service}: missing video"
        );
    }
    let duration = info["format"]["duration"]
        .as_str()
        .unwrap()
        .parse::<f64>()
        .unwrap();
    assert!(duration > 0.0 && result.size > 1024);
    if let Some(expected) = expected_duration.filter(|duration| *duration > 0.0) {
        let expected = expected - result.info["tiktok_outro_seconds"].as_f64().unwrap_or(0.0);
        if (duration - expected).abs() > (expected * 0.02).max(3.0) {
            let retained = temp.keep();
            println!(
                "{service}: incomplete artifacts retained at {}",
                retained.display()
            );
        }
        assert!(
            (duration - expected).abs() <= (expected * 0.02).max(3.0),
            "{service}: incomplete duration {duration}/{expected}"
        );
    }
    let decoded = tokio::time::timeout(
        Duration::from_secs(600),
        tokio::process::Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-xerror", "-i"])
            .arg(&result.path)
            .args(["-f", "null", "-"])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("full decode deadline")
    .expect("start FFmpeg decoder");
    assert!(decoded.status.success(), "{service}: full decode failed");
    println!(
        "{service}: PASS bytes={} download_seconds={download_seconds:.3} MiB_per_second={:.3} duration={duration:.3}",
        result.size,
        result.size as f64 / 1_048_576.0 / download_seconds
    );
}

macro_rules! sample {
    ($name:ident, $service:literal, $url:literal, $audio:literal) => {
        #[tokio::test]
        #[ignore = "complete public provider download with FFmpeg/ffprobe"]
        async fn $name() {
            full_sample($service, $url, $audio).await;
        }
    };
}

sample!(
    netflix_open_full_film,
    "NetflixOpenFilm",
    "https://www.netflix.com/title/17017662",
    false
);
sample!(
    tiktok_download_variant_outro_probe,
    "TikTokDownloadVariant",
    "https://www.tiktok.com/@tiktok/video/7106594312292453675",
    false
);
sample!(
    his_girl_friday_open_full_film,
    "NetflixOpenFilm",
    "https://www.netflix.com/title/60003729",
    false
);
sample!(
    distributor_youtube_open_full_film,
    "YouTubeOpenFilm",
    "https://www.netflix.com/title/80184131",
    false
);
sample!(
    distributor_unlabelled_youtube_full_film,
    "YouTubeOpenFilm",
    "https://www.kinopoisk.ru/film/7724/",
    false
);
sample!(
    commons_attributed_open_film,
    "CommonsCredit",
    "https://www.kinopoisk.ru/film/420145/",
    false
);
sample!(
    commons_open_full_film,
    "CommonsOpenFilm",
    "https://www.netflix.com/title/17512136",
    false
);

#[tokio::test]
#[ignore = "inspects the user-reported public page and its embedded player API"]
async fn four_k_film_embedded_player_formats() {
    let proxy = std::env::var("VIDEODOCK_TEST_PROXY").ok();
    let media = Catalog::new(proxy.as_deref())
        .unwrap()
        .inspect(
            "https://4kfilm.fans/655-sherlok-holms-2009-smotret-onlajn-4k.html",
            &Auth::default(),
        )
        .await
        .expect("public embedded video metadata");
    let formats = videodock_media::choose_formats(
        &media.formats,
        &Selection {
            quality: 1080,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(formats.iter().any(|format| format.height == Some(1080)));
    assert!(formats.iter().any(|format| format.has_audio()));
    assert!(
        media
            .duration
            .is_some_and(|seconds| (7600.0..7800.0).contains(&seconds))
    );
    let format = &formats[0];
    let catalog = Catalog::new(proxy.as_deref()).unwrap();
    let mut request = catalog
        .client()
        .get(&format.url)
        .header("Range", "bytes=0-1023");
    for (name, value) in &format.headers {
        request = request.header(name, value);
    }
    let response = request.send().await;
    assert!(response.is_ok(), "public media request failed");
    let response = response.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.content_length(), Some(1024));
    let bytes = response.bytes().await;
    assert!(bytes.is_ok(), "public media response interrupted");
    assert_eq!(&bytes.unwrap()[4..8], b"ftyp");
}

sample!(vimeo, "Vimeo", "https://vimeo.com/76979871", false);
sample!(
    facebook_public,
    "Facebook",
    "https://www.facebook.com/cnn/videos/10155529876156509/",
    false
);
sample!(
    likee_profile,
    "Likee-profile",
    "https://likee.video/@ttgymgirl",
    false
);
sample!(
    likee_public,
    "Likee",
    "https://likee.video/@huynh_hong_quan_/video/7093444807096327263",
    false
);
sample!(
    naver_legacy,
    "NaverTV",
    "https://tv.naver.com/v/101180476",
    false
);
sample!(
    vimeo_public,
    "Vimeo-public",
    "https://vimeo.com/33951933",
    false
);
sample!(
    dailymotion,
    "Dailymotion",
    "https://www.dailymotion.com/video/x84sh87",
    false
);
sample!(
    soundcloud,
    "SoundCloud",
    "https://soundcloud.com/forss/flickermood",
    true
);
sample!(
    twitch,
    "Twitch",
    "https://clips.twitch.tv/CrispyJollyGullHassaanChop-nPlLKGxGRcBj37e4",
    false
);
sample!(
    bilibili,
    "BiliBili",
    "https://www.bilibili.com/video/BV1xx411c7mD",
    false
);
sample!(rumble, "Rumble", "https://rumble.com/embed/v5hzoa5/", false);
sample!(
    niconico,
    "NicoVideo",
    "https://www.nicovideo.jp/watch/sm9",
    false
);
sample!(
    flickr,
    "Flickr",
    "https://www.flickr.com/photos/24354425@N03/55620471687",
    false
);
sample!(
    bitchute,
    "BitChute",
    "https://www.bitchute.com/video/aF9jQK57yx0B",
    false
);
sample!(
    tiktok,
    "TikTok",
    "https://www.tiktok.com/@tiktok/video/7106594312292453675",
    false
);
sample!(
    tiktok_adaptive_audio,
    "TikTok-adaptive-audio",
    "https://www.tiktok.com/@an1mu_official/video/7699773233578495250",
    false
);
sample!(
    tiktok_reported_kitashura,
    "TikTok-reported-kitashura",
    "https://www.tiktok.com/@kitashura/video/7706220565195017505",
    false
);
sample!(
    tiktok_reported_shintaro,
    "TikTok-reported-shintaro",
    "https://www.tiktok.com/@shintaro.editor/video/7701930464302435615",
    false
);
sample!(
    tiktok_reported_403,
    "TikTok-reported-403",
    "https://www.tiktok.com/@bsisisv5/video/7694915598815481089",
    false
);
sample!(
    tumblr,
    "Tumblr",
    "https://www.tumblr.com/staff/653731604461682688/potatoes-are-neat-right-heres-one-cooking-in-a",
    false
);
sample!(
    generic,
    "Generic",
    "https://media.w3.org/2010/05/sintel/trailer.mp4",
    false
);

#[tokio::test]
#[ignore = "checks a streaming response longer than the 30-second metadata deadline"]
async fn media_client_has_idle_timeout_instead_of_total_deadline() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/slow", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0; 4096];
        assert!(stream.read(&mut request).await.unwrap() > 0);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        for _ in 0..7 {
            tokio::time::sleep(Duration::from_secs(5)).await;
            stream.write_all(b"x").await.unwrap();
        }
    });
    let response = Catalog::new(None)
        .unwrap()
        .client()
        .get(address)
        .send()
        .await
        .unwrap();
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"xxxxxxx");
    server.await.unwrap();
}
