//! Whether a captured frame actually holds a picture.
//!
//! Desktop Duplication will happily hand back a full-size, all-zero surface when
//! the output is not producing (display powered off, link dropped, some virtual
//! adapters). Frame *counts* cannot tell that apart from a working session, so a
//! session asks this before it claims to be mirroring anything.

/// What a sampled frame contained. Sampling keeps the check cheap on the frame
/// that is about to be encoded anyway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Liveness {
    pub samples: usize,
    pub lit: usize,
    pub max_channel: u8,
}

impl Liveness {
    /// Every sampled pixel was exactly black.
    pub fn is_blank(&self) -> bool {
        self.samples > 0 && self.lit == 0
    }
}

/// Number of points sampled along each edge; about 2300 reads per judgement,
/// small enough to run on the first frame without measuring.
const GRID: usize = 48;

/// Sample a BGRA frame on a fixed grid.
pub fn of_bgra(width: u32, height: u32, data: &[u8]) -> Liveness {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || data.len() < w * h * 4 {
        return Liveness { samples: 0, lit: 0, max_channel: 0 };
    }
    let step_x = (w / GRID).max(1);
    let step_y = (h / GRID).max(1);
    let mut samples = 0;
    let mut lit = 0;
    let mut max_channel = 0u8;
    let mut y = step_y / 2;
    while y < h {
        let mut x = step_x / 2;
        while x < w {
            let at = (y * w + x) * 4;
            let peak = data[at].max(data[at + 1]).max(data[at + 2]);
            max_channel = max_channel.max(peak);
            samples += 1;
            if peak != 0 {
                lit += 1;
            }
            x += step_x;
        }
        y += step_y;
    }
    Liveness { samples, lit, max_channel }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_black_surface_is_blank() {
        // Anchor: the same buffer with one lit pixel is *not* blank.
        let mut data = vec![0u8; 64 * 64 * 4];
        assert!(of_bgra(64, 64, &data).is_blank());

        data[(32 * 64 + 32) * 4 + 1] = 7;
        let lit = of_bgra(64, 64, &data);
        assert!(!lit.is_blank(), "{lit:?}");
        assert_eq!(lit.max_channel, 7);
    }

    #[test]
    fn a_short_or_empty_buffer_is_not_judged() {
        let empty = of_bgra(64, 64, &[]);
        assert_eq!(empty.samples, 0);
        assert!(!empty.is_blank(), "no samples means no verdict");
    }

    #[test]
    fn sampling_reaches_every_region_of_the_frame() {
        let (w, h) = (320usize, 200usize);
        let mut data = vec![0u8; w * h * 4];
        // Blocks, not single pixels: the grid is deliberately sparse, so the
        // property under test is that content near each edge is seen at all.
        for (fx, fy) in [(0.1f64, 0.1f64), (0.9, 0.1), (0.1, 0.9), (0.9, 0.9)] {
            let cx = (w as f64 * fx) as usize;
            let cy = (h as f64 * fy) as usize;
            for y in cy - 3..=cy + 3 {
                for x in cx - 3..=cx + 3 {
                    data[(y * w + x) * 4 + 2] = 255;
                }
            }
        }
        let seen = of_bgra(w as u32, h as u32, &data);
        assert!(seen.lit >= 4, "corner content was missed: {seen:?}");
    }
}
