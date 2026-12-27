//! Camera output selection and crop coordinates independent of Android.
pub type Size = (i32, i32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Streams {
    pub preview: Size,
    pub photo: Size,
}

/// PRIVATE (SurfaceView) and JPEG use output rows of the NDK stream map.
/// Prefer a matching pair to keep the viewfinder faithful to the still image.
/// Keep sensor allocations bounded on small devices.
pub fn streams(configs: &[i32]) -> Option<Streams> {
    let valid = |format, max_len, max_pixels| {
        configs
            .as_chunks::<4>()
            .0
            .iter()
            .filter_map(move |r| {
                let (w, h) = (r[1], r[2]);
                (r[0] == format
                    && r[3] == 0
                    && w.min(h) >= 240
                    && w.max(h) <= max_len
                    && i64::from(w) * i64::from(h) <= max_pixels)
                    .then_some((w, h))
            })
            .collect::<Vec<_>>()
    };
    let still = valid(256, 2560, 4_000_000);
    let mut preview = valid(34, 1920, 2_073_600);
    if preview.is_empty() {
        preview = valid(35, 1920, 2_073_600);
    }
    let mut best = None;
    for &(w, h) in &still {
        for &(x, y) in &preview {
            let mismatch = (w * y - x * h).abs() * 100 / (x * h);
            let rank = (
                w.min(h) >= 720,
                mismatch <= 2,
                w * h,
                -mismatch,
                x.min(y) >= 480,
                -(x * y - 921_600).abs(),
            );
            if best.is_none_or(|(old, _)| rank > old) {
                best = Some((
                    rank,
                    Streams {
                        preview: (x, y),
                        photo: (w, h),
                    },
                ));
            }
        }
    }
    best.map(|(_, s)| s)
}

pub fn angle(sensor: i32, display: i32, front: bool) -> i32 {
    (sensor + if front { display } else { -display }).rem_euclid(360)
}
pub fn fit((w, h): Size, (x, y): Size, angle: i32) -> Size {
    let (w, h) = if angle % 180 != 0 { (h, w) } else { (w, h) };
    if x <= 0 || y <= 0 || w <= 0 || h <= 0 {
        return (0, 0);
    }
    let scale = (x as f64 / w as f64).min(y as f64 / h as f64);
    (
        (scale * w as f64).round() as i32,
        (scale * h as f64).round() as i32,
    )
}

/// Percentages of the visible (rotated) photo, clockwise from left.
/// Bitmap.createBitmap applies the crop to raw pixels before rotating.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Framing {
    pub angle: i32,
    pub edges: [i32; 4],
}
impl Framing {
    pub fn turned(self) -> Self {
        let [left, top, right, bottom] = self.edges;
        Self {
            angle: (self.angle + 90) % 360,
            edges: [bottom, left, top, right],
        }
    }
    pub fn rect(self, (w, h): Size) -> [i32; 4] {
        let mut e = self.edges.map(|x| x.clamp(0, 45));
        e.rotate_left((self.angle.rem_euclid(360) / 90) as usize);
        let left = w * e[0] / 100;
        let top = h * e[1] / 100;
        [
            left,
            top,
            w - left - w * e[2] / 100,
            h - top - h * e[3] / 100,
        ]
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn choose_match_ignore_inputs_and_huge_rows() {
        let items = [
            34, 1280, 720, 0, 34, 640, 480, 0, 256, 4000, 3000, 0, 256, 1920, 1080, 1, 256, 1600,
            1200, 0, 256, 2048, 1536, 0, 256, 1920, 800, 0,
        ];
        assert_eq!(
            streams(&items),
            Some(Streams {
                preview: (640, 480),
                photo: (2048, 1536)
            })
        );
        assert_eq!(streams(&[256, 1280, 720, 0]), None);
        assert!(streams(&[256, 1280, 720, 0, 35, 1280, 720, 0]).is_some());
        assert!(streams(&[256, i32::MAX, i32::MAX, 0, 34, 1024, 768, 0]).is_none());
    }
    #[test]
    fn orient_and_fit_within_viewfinder() {
        assert_eq!(angle(90, 180, false), 270);
        assert_eq!(angle(270, 90, true), 0);
        assert_eq!(fit((1280, 720), (720, 960), 90), (540, 960));
        assert_eq!(fit((1280, 720), (720, 960), 180), (720, 405));
    }
    #[test]
    fn rotate_four_times_keeps_crop_in_original_pixels() {
        let start = Framing {
            angle: 90,
            edges: [10, 20, 30, 40],
        };
        let mut f = start;
        for _ in 0..4 {
            assert_eq!(f.rect((1200, 800)), [240, 240, 480, 480]);
            f = f.turned();
        }
        assert_eq!(f, start);
        assert_eq!(
            Framing {
                angle: 180,
                edges: [90, -1, 100, 100]
            }
            .rect((100, 100)),
            [45, 45, 10, 55]
        );
    }
}
