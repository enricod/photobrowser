use std::path::Path;
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};

use jxl_oxide::{AllocTracker, EnumColourEncoding, JxlImage, Moxcms, RenderingIntent};

use super::{DecodeError, Rgba};

/// Caps on one decode. jxl-oxide keeps f32 planes, about 25–32 bytes per pixel at peak.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Larger images are refused before any pixel memory is allocated.
    pub max_pixels: u64,
    /// jxl-oxide's own allocations over this fail with an error instead of aborting.
    pub max_bytes: usize,
}

impl Limits {
    /// 150 MP covers 100 MP medium format; 4 GiB fits that at jxl-oxide's peak.
    pub const DEFAULT: Limits = Limits {
        max_pixels: 150_000_000,
        max_bytes: 4 << 30,
    };
}

/// Counting semaphore: at most `max` holders at once.
pub struct Slots {
    max: usize,
    in_use: Mutex<usize>,
    freed: Condvar,
}

pub struct Slot<'a>(&'a Slots);

impl Slots {
    pub fn new(max: usize) -> Slots {
        Slots {
            max,
            in_use: Mutex::new(0),
            freed: Condvar::new(),
        }
    }

    pub fn acquire(&self) -> Slot<'_> {
        let mut n = self.lock();
        while *n >= self.max {
            n = self.freed.wait(n).unwrap_or_else(|e| e.into_inner());
        }
        *n += 1;
        Slot(self)
    }

    fn lock(&self) -> MutexGuard<'_, usize> {
        self.in_use.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        *self.0.lock() -= 1;
        self.0.freed.notify_one();
    }
}

/// Concurrent JXL decodes. Each one is already multithreaded (rayon) and can take
/// hundreds of MB, so one per job-pool worker would only multiply peak memory.
static DECODE_SLOTS: LazyLock<Slots> = LazyLock::new(|| {
    let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
    Slots::new((cpus / 4).clamp(2, 4))
});

/// JPEG XL → upright sRGB RGBA8 at native size. Animated files give their first frame.
///
/// Orientation lives in the codestream and jxl-oxide applies it, so the caller must not
/// apply the EXIF orientation again.
pub fn decode_jxl(path: &Path) -> Result<Rgba, DecodeError> {
    let _slot = DECODE_SLOTS.acquire();
    decode_jxl_limited(path, Limits::DEFAULT)
}

fn decode_jxl_limited(path: &Path, limits: Limits) -> Result<Rgba, DecodeError> {
    let err = |e: Box<dyn std::error::Error + Send + Sync>| DecodeError::Jxl(e.to_string());
    let mut image = JxlImage::builder()
        .alloc_tracker(AllocTracker::with_limit(limits.max_bytes))
        .open(path)
        .map_err(err)?;
    let pixels = u64::from(image.width()) * u64::from(image.height());
    if pixels > limits.max_pixels {
        return Err(DecodeError::Jxl(format!(
            "{}x{} is over the {} pixel limit",
            image.width(),
            image.height(),
            limits.max_pixels
        )));
    }
    image.set_cms(Moxcms);
    image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    if image.num_loaded_keyframes() == 0 {
        return Err(DecodeError::Jxl("no complete frame".into()));
    }

    let (w, h, channels, buf) = {
        let render = image.render_frame(0).map_err(err)?;
        let mut stream = render.stream();
        let (w, h, channels) = (stream.width(), stream.height(), stream.channels() as usize);
        let mut buf = vec![0u8; w as usize * h as usize * channels];
        stream.write_to_buffer(&mut buf);
        (w, h, channels, buf)
    };
    // The f32 planes are the bulk of the peak: free them before the RGBA copy.
    drop(image);

    // sRGB output always has 3 colour channels; 1 and 2 are defensive.
    let data = match channels {
        1 => buf.iter().flat_map(|&v| [v, v, v, 255]).collect(),
        2 => buf
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|&[v, a]| [v, v, v, a])
            .collect(),
        3 => buf
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|&[r, g, b]| [r, g, b, 255])
            .collect(),
        4 => buf,
        n => return Err(DecodeError::Jxl(format!("unsupported channel count {n}"))),
    };
    Ok(Rgba::new(w, h, data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn fixture(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/jxl")
            .join(name)
    }

    #[test]
    fn image_over_pixel_budget_is_error() {
        let limits = Limits {
            max_pixels: 64 * 32 - 1,
            max_bytes: usize::MAX,
        };
        let r = decode_jxl_limited(&fixture("two_tone.jxl"), limits);
        assert!(matches!(r, Err(DecodeError::Jxl(_))), "{r:?}");
    }

    #[test]
    fn allocation_over_byte_budget_is_error_not_abort() {
        let limits = Limits {
            max_pixels: u64::MAX,
            max_bytes: 1024,
        };
        let r = decode_jxl_limited(&fixture("two_tone.jxl"), limits);
        assert!(matches!(r, Err(DecodeError::Jxl(_))), "{r:?}");
    }

    #[test]
    fn default_limits_decode_normal_file() {
        let img = decode_jxl_limited(&fixture("two_tone.jxl"), Limits::DEFAULT).unwrap();
        assert_eq!((img.width, img.height), (64, 32));
    }

    #[test]
    fn slots_cap_concurrent_holders() {
        let slots = Arc::new(Slots::new(2));
        let (now, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let (slots, now, peak) = (slots.clone(), now.clone(), peak.clone());
                std::thread::spawn(move || {
                    let _slot = slots.acquire();
                    let n = now.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(n, Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    now.fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(peak.load(Ordering::SeqCst), 2);
    }
}
