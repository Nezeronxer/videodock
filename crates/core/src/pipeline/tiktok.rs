use super::*;

const WIDTH: usize = 128;
const HEIGHT: usize = 96;

fn card_background(frame: &[u8]) -> bool {
    frame.len() == WIDTH * HEIGHT * 3
        && frame
            .chunks_exact(3)
            .filter(|rgb| {
                rgb[0].abs_diff(12) <= 9 && rgb[1].abs_diff(15) <= 9 && rgb[2].abs_diff(25) <= 9
            })
            .count()
            * 100
            >= WIDTH * HEIGHT * 80
}

fn logo_matches(frame: &[u8], top: usize, bottom: usize, footer: bool) -> bool {
    let bright = |x: usize, y: usize| frame[(y * WIDTH + x) * 3..][..3].iter().all(|&c| c > 90);
    let (mut left, mut right, mut first, mut last) = (WIDTH, 0, HEIGHT, 0);
    for y in top..bottom {
        for x in 0..WIDTH {
            if bright(x, y) {
                left = left.min(x);
                right = right.max(x + 1);
                first = first.min(y);
                last = last.max(y + 1);
            }
        }
    }
    if right <= left || !(14..=44).contains(&(right - left)) || (left + right).abs_diff(WIDTH) > 6 {
        return false;
    }
    // Scale-normalized luminance fingerprints for the stacked logo and the small footer wordmark.
    let reference: [u16; 8] = if footer {
        [0x79a, 0x79a, 0x79a, 0x9ef, 0x9ef, 0x9ef, 0x867, 0x867]
    } else {
        [0x010, 0x018, 0x0d0, 0x190, 0x1e0, 0x000, 0xf3a, 0x7bf]
    };
    let mut differences = 0;
    for (row, pattern) in reference.into_iter().enumerate() {
        let y0 = first + (last - first) * row / 8;
        let y1 = (first + (last - first) * (row + 1) / 8).max(y0 + 1);
        let mut bits = 0u16;
        for column in 0..12 {
            let x0 = left + (right - left) * column / 12;
            let x1 = left + (right - left) * (column + 1) / 12;
            let count: usize = (y0..y1)
                .map(|y| (x0..x1).filter(|&x| bright(x, y)).count())
                .sum();
            bits = bits << 1 | u16::from(count * 100 >= 35 * (y1 - y0) * (x1 - x0));
        }
        differences += (bits ^ pattern).count_ones();
    }
    differences <= 15
}

fn logo_region(frame: &[u8]) -> Option<std::ops::Range<usize>> {
    if !card_background(frame) {
        return None;
    }
    let bar = (42..70).find(|&y| {
        frame[y * WIDTH * 3..(y + 1) * WIDTH * 3]
            .chunks_exact(3)
            .filter(|rgb| rgb.iter().all(|&c| c > 90))
            .count()
            > WIDTH / 4
    })?;
    if logo_matches(frame, 3, bar - 2, false) {
        Some(3 * WIDTH * 3..(bar - 2) * WIDTH * 3)
    } else if logo_matches(frame, 80, HEIGHT, true) {
        Some(80 * WIDTH * 3..HEIGHT * WIDTH * 3)
    } else {
        None
    }
}

fn same_logo(current: &[u8], reference: &[u8]) -> bool {
    let mut shared = 0;
    let mut total = 0;
    for (a, b) in current.chunks_exact(3).zip(reference.chunks_exact(3)) {
        let a = a.iter().all(|&v| v > 90);
        let b = b.iter().all(|&v| v > 90);
        shared += usize::from(a && b);
        total += usize::from(a || b);
    }
    total > 0 && shared * 100 >= total * 60
}

// A B-frame before the cut can use a later frame as a decoding reference.
// Packet copy is safe only if the retained frames form a prefix in decode order.
pub(super) async fn can_copy_prefix(
    file: &Path,
    end: f64,
    cancel: &CancellationToken,
) -> Result<bool> {
    let mut cmd = Command::new(crate::platform::media_tool("ffprobe"));
    cmd.args([
        "-v",
        "error",
        "-protocol_whitelist",
        "file,pipe,crypto,data",
        "-select_streams",
        "v:0",
        "-read_intervals",
    ])
    .arg(format!("{:.6}%+#4096", (end - 1.0).max(0.0)))
    .args(["-show_entries", "packet=pts_time", "-of", "csv=p=0"])
    .arg(file)
    .kill_on_drop(true);
    let report = tokio::select! {
        _ = cancel.cancelled() => bail!("Загрузка приостановлена"),
        result = cmd.output() => result?,
    };
    if !report.status.success() {
        return Ok(false);
    }
    let mut retained = false;
    let mut discarded = false;
    let timestamps = String::from_utf8_lossy(&report.stdout);
    for line in timestamps.lines().filter(|line| !line.is_empty()) {
        let Ok(pts) = line.trim_end_matches(',').parse::<f64>() else {
            return Ok(false);
        };
        if pts >= end - 0.000001 {
            discarded = true;
        } else if discarded {
            return Ok(false);
        } else {
            retained = true;
        }
    }
    Ok(retained && discarded && timestamps.lines().count() < 4096)
}

pub(super) async fn cutoff(
    file: &Path,
    duration: f64,
    cancel: &CancellationToken,
) -> Result<Option<f64>> {
    if !duration.is_finite() || duration < 2.0 {
        return Ok(None);
    }
    let frames = tempfile::tempdir_in(file.parent().context("Нет каталога видео")?)?;
    // Preserve presentation timestamps, including variable-rate video. Cap temporary files at 18 MiB.
    let mut cmd = Command::new(crate::platform::media_tool("ffmpeg"));
    cmd.args([
        "-nostdin",
        "-v",
        "error",
        "-protocol_whitelist",
        "file,pipe,crypto,data",
        "-copyts",
        "-start_at_zero",
        "-ss",
    ])
    .arg(format!("{:.6}", (duration - 6.0).max(0.0)))
    .arg("-i")
    .arg(file)
    .args([
        "-map",
        "0:v:0",
        "-vf",
        "scale=128:96:flags=area",
        "-pix_fmt",
        "rgb24",
        "-threads",
        "1",
        "-c:v",
        "rawvideo",
        "-fps_mode",
        "passthrough",
        "-enc_time_base",
        "1:1000000",
        "-frames:v",
        "481",
        "-f",
        "image2",
        "-frame_pts",
        "1",
    ])
    .arg(frames.path().join("%012d.rgb"))
    .stderr(Stdio::null())
    .kill_on_drop(true);
    let status = tokio::select! {
        _ = cancel.cancelled() => bail!("Загрузка приостановлена"),
        result = cmd.status() => result?,
    };
    if !status.success() {
        return Ok(None);
    }
    let mut samples = Vec::new();
    for entry in std::fs::read_dir(frames.path())? {
        let path = entry?.path();
        if let Some(us) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<u64>().ok())
        {
            samples.push((us, path));
        }
    }
    samples.sort_unstable();
    let Some((end, last)) = samples.last() else {
        return Ok(None);
    };
    if samples.len() == 481 || (duration - *end as f64 / 1e6).abs() > 0.25 {
        return Ok(None);
    }
    let reference = std::fs::read(last)?;
    let Some(region) = logo_region(&reference) else {
        return Ok(None);
    };
    let mut first = None;
    let mut confirmed = false;
    for (us, path) in samples.iter().rev() {
        ensure!(!cancel.is_cancelled(), "Загрузка приостановлена");
        let frame = std::fs::read(path)?;
        if !card_background(&frame)
            || !same_logo(&frame[region.clone()], &reference[region.clone()])
        {
            return Ok(first.filter(|&t| confirmed && (1.0..=5.0).contains(&(duration - t))));
        }
        if !confirmed && end - us >= 300_000 {
            confirmed = logo_region(&frame).is_some();
        }
        first = Some(*us as f64 / 1e6);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "set VIDEODOCK_TEST_TIKTOK_SAMPLE to outro-positive/sample-1.mp4"]
    async fn a_creator_title_on_the_same_background_is_retained() {
        let source = std::env::var_os("VIDEODOCK_TEST_TIKTOK_SAMPLE").unwrap();
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("title.mp4");
        let filter = "drawbox=color=0x0c0f19:t=fill:enable='between(t,24,24.69)',drawbox=x=iw/3:y=ih/2:w=iw/3:h=ih/20:color=white:t=fill:enable='between(t,24,24.69)'";
        assert!(
            Command::new("ffmpeg")
                .args(["-v", "error", "-i"])
                .arg(source)
                .args([
                    "-vf",
                    filter,
                    "-c:v",
                    "libx264",
                    "-preset",
                    "ultrafast",
                    "-c:a",
                    "copy"
                ])
                .arg(&path)
                .status()
                .await
                .unwrap()
                .success()
        );
        let cut = cutoff(&path, 28.723, &CancellationToken::new())
            .await
            .unwrap()
            .unwrap();
        assert!((cut - 24.7).abs() < 0.02, "creator title cut at {cut}");
    }
}
