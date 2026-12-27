//! Select a bounded set of approximate seek times. The original movie is
//! never a model input. A decoder can return a frame near the requested time.
pub fn supported(name: &str, mime: &str) -> bool {
    mime.get(..6)
        .is_some_and(|s| s.eq_ignore_ascii_case("video/"))
        || name.rsplit_once('.').is_some_and(|(_, extension)| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "mp4" | "m4v" | "mkv" | "webm" | "mov" | "3gp" | "avi"
            )
        })
}
pub fn times(duration_ms: u64) -> Option<Vec<u64>> {
    if !(1..=7 * 24 * 60 * 60 * 1_000).contains(&duration_ms) {
        return None;
    }
    let count = duration_ms.div_ceil(1_500).clamp(1, 4);
    Some(
        (0..count)
            .map(|i| duration_ms * (2 * i + 1) / (2 * count))
            .collect(),
    )
}
pub fn shape(w: u64, h: u64, rotation: u64) -> Option<(i32, i32)> {
    // Limit input dimensions as well as the extracted bitmap.
    if !matches!(rotation, 0 | 90 | 180 | 270)
        || !(1..=8192).contains(&w)
        || !(1..=8192).contains(&h)
        || w * h > 36_000_000
    {
        return None;
    }
    let scale = w.max(h).max(1024);
    let (w, h) = (
        (w * 1024 / scale).max(1) as i32,
        (h * 1024 / scale).max(1) as i32,
    );
    if matches!(rotation, 90 | 270) {
        Some((h, w))
    } else {
        Some((w, h))
    }
}
pub fn stamp(ms: u64) -> String {
    let secs = ms / 1000;
    let prefix = if secs >= 3600 {
        format!("{}:", secs / 3600)
    } else {
        String::new()
    };
    format!(
        "{prefix}{:02}:{:02}.{:03}",
        (secs / 60) % 60,
        secs % 60,
        ms % 1000
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_long_vertical_and_rejected_inputs() {
        assert!(supported("Фильм.MP4", "application/octet-stream"));
        assert!(supported("без_расширения", "video/webm"));
        assert!(!supported("a.mp4.zip", "application/zip"));
        assert_eq!(times(0), None);
        assert_eq!(times(u64::MAX), None);
        assert_eq!(times(1000).unwrap(), vec![500]);
        assert_eq!(times(8000).unwrap(), vec![1000, 3000, 5000, 7000]);
        assert_eq!(stamp(3_630_123), "1:00:30.123");
        assert_eq!(shape(1920, 1080, 90), Some((576, 1024)));
        assert_eq!(shape(640, 360, 0), Some((640, 360)));
        assert_eq!(shape(u64::MAX, 1, 0), None);
        assert_eq!(shape(0, 12, 0), None);
    }
}
