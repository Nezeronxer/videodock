use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_util::sync::CancellationToken;
use videodock_core::{adaptive::download_hls, transfer::Limiter};
use videodock_media::Format;

async fn request(listener: &TcpListener) -> (TcpStream, String) {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut buf = Vec::new();
    while !buf.ends_with(b"\r\n\r\n") {
        assert!(stream.read_buf(&mut buf).await.unwrap() > 0 && buf.len() < 8192);
    }
    (stream, String::from_utf8(buf).unwrap())
}

async fn send(mut stream: TcpStream, body: &[u8]) {
    stream
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    stream.write_all(body).await.unwrap();
}

async fn run(listener: &TcpListener, dir: &std::path::Path) -> anyhow::Result<Vec<u8>> {
    let format = Format {
        url: format!("http://{}/list.m3u8", listener.local_addr()?),
        ..Default::default()
    };
    let cached = dir.join("segment-0.bin").is_file();
    let path = download_hls(
        &reqwest::Client::builder().no_proxy().build()?,
        &format,
        dir,
        &CancellationToken::new(),
        &Limiter::new(0),
        Arc::new(move |progress| {
            if cached {
                assert_eq!(
                    progress.speed, 0.0,
                    "cached bytes inflated the network speed"
                );
            }
        }),
    )
    .await?;
    Ok(tokio::fs::read(path).await?)
}

#[tokio::test]
async fn parallel_hls_keeps_order_reuses_key_and_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let manifest = b"#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-KEY:METHOD=AES-128,URI=\"key\"\n#EXTINF:1,\n0\n#EXTINF:1,\n1\n#EXTINF:1,\n2\n#EXT-X-KEY:METHOD=NONE\n#EXTINF:1,\n3\n#EXT-X-ENDLIST\n";
    let server = async {
        send(request(&listener).await.0, manifest).await;
        let (socket, req) = request(&listener).await;
        assert!(req.starts_with("GET /key "));
        let key = [7u8; 16];
        send(socket, &key).await;
        // Require three simultaneous requests, then force out-of-order replies.
        let mut sockets = Vec::new();
        for _ in 0..3 {
            let (socket, req) = request(&listener).await;
            let index = req.as_bytes()[5] - b'0';
            assert!(index < 3);
            sockets.push((index, socket));
        }
        sockets.sort_by_key(|v| v.0);
        for (index, socket) in sockets.into_iter().rev() {
            let iv = u128::from(index).to_be_bytes();
            let body = cbc::Encryptor::<aes::Aes128>::new((&key).into(), (&iv).into())
                .encrypt_padded_vec_mut::<Pkcs7>(&[b'a' + index]);
            send(socket, &body).await;
        }
        let (socket, req) = request(&listener).await;
        assert!(req.starts_with("GET /3 "));
        send(socket, b"d").await;
        send(request(&listener).await.0, manifest).await;
    };
    let client = async {
        for _ in 0..2 {
            assert_eq!(run(&listener, dir.path()).await.unwrap(), b"abcd");
        }
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(server, client);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn hls_rejects_mismatched_end_even_when_body_length_matches() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = async {
        send(request(&listener).await.0,b"#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\n#EXT-X-BYTERANGE:3@1\nfile\n#EXT-X-ENDLIST\n").await;
        let (mut socket, req) = request(&listener).await;
        assert!(req.to_lowercase().contains("range: bytes=1-3"));
        socket.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 1-4/5\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc").await.unwrap();
    };
    let (_, result) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(server, run(&listener, dir.path()))
    })
    .await
    .unwrap();
    assert!(result.unwrap_err().to_string().contains("диапазон HLS"));
    assert!(!dir.path().join("assembled.ts").exists());
}
