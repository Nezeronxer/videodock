use anyhow::{Result, ensure};
use serde_json::json;
use std::{io, sync::Arc};
use tokio_util::sync::CancellationToken;
use videodock_core::{pipeline, transfer::Limiter};
use videodock_media::{Auth, Selection, catalog::Catalog};

#[tokio::main(worker_threads = 3)]
async fn main() {
    if let Err(e) = run().await {
        println!("{}", json!({"error":e.to_string()}));
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let args: serde_json::Value = serde_json::from_str(&line)?;
    let url = args["url"].as_str().unwrap_or_default();
    let source = videodock_media::validate_url(url)?;
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    std::thread::spawn(move || {
        let _ = io::stdin().read_line(&mut String::new());
        stop.cancel();
    });
    let catalog = Catalog::new(None)?;
    let youtube = videodock_media::youtube::is_youtube_host(source.host_str().unwrap_or_default());
    let mut auth = Auth::default();
    if youtube {
        if let Some(token) = args["youtubeToken"].as_str() {
            ensure!(!token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()), "Некорректный ответ Google");
            auth.youtube_token = Some(token.to_owned());
        }
    }
    let media = tokio::select! {
        _ = cancel.cancelled() => return Ok(()),
        value = catalog.inspect(url, &auth) => value?,
    };
    if !media.entries.is_empty() && media.formats.is_empty() {
        ensure!(args["nested"] != true, "Вложенный плейлист");
        println!(
            "{}",
            json!({"entries":media.entries.iter().map(|e| &e.url).collect::<Vec<_>>()})
        );
        return Ok(());
    }
    println!("{}", json!({"title":media.title}));
    let selection: Selection = serde_json::from_value(args["selection"].clone())?;
    let options = pipeline::Options {
        selection,
        output_dir: std::env::current_dir()?.join("ready"),
        filename: media
            .title
            .rsplit_once('.')
            .filter(|(_, ext)| {
                matches!(
                    ext.to_lowercase().as_str(),
                    "mp4" | "m4a" | "mov" | "webm" | "mkv" | "mp3" | "wav" | "flac"
                )
            })
            .map(|_| pipeline::safe_name(&media.title)),
        embed_subtitles: true,
        tags: true,
        skip_duplicates: false,
    };
    let id = media.id.clone();
    let download = |media, dir: &str| {
        pipeline::run(
            media,
            catalog.client(),
            options.clone(),
            dir.into(),
            cancel.clone(),
            Arc::new(Limiter::new(0)),
            Arc::new(|p| {
                println!(
                    "{}",
                    json!({"phase":p.phase,"bytes":p.downloaded,"percent":p.percent,"speed":p.speed})
                );
            }),
        )
    };
    let out = match download(media, "parts").await {
        Err(e)
            if youtube
                && !id.is_empty()
                && !cancel.is_cancelled()
                && e.is::<videodock_core::transfer::MediaForbidden>() =>
        {
            let adapter = videodock_media::youtube::YouTube::new(None).await?;
            let fresh = tokio::select! {
                _ = cancel.cancelled() => return Ok(()),
                value = adapter.alternate_video(&id, url, &auth) => value?,
            };
            ensure!(fresh.id == id, "YouTube вернул другое видео");
            download(fresh, "alternate").await?
        }
        result => result?,
    };
    println!(
        "{}",
        json!({"resolution":out.info["streams"].as_array().into_iter().flatten().find(|s|s["codec_type"]=="video").map(|s|format!("{}x{}",s["width"],s["height"])), "file":out.path,"size":out.size,"duration":out.info["format"]["duration"], "tracks":out.info["streams"].as_array().into_iter().flatten().filter_map(|s|s["codec_type"].as_str()).collect::<Vec<_>>()})
    );
    Ok(())
}
