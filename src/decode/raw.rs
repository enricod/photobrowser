use std::path::Path;

use super::{DecodeError, Rgba, helper, jpeg};
use crate::exif;
use crate::libraw::{Raw, Rgb16, flip_to_orientation};

/// Full view never uses a preview smaller than this.
const MIN_FULL_PREVIEW_EDGE: u32 = 1024;

fn needed_edge(target_edge: u32) -> u32 {
    if target_edge == 0 {
        MIN_FULL_PREVIEW_EDGE
    } else {
        target_edge.min(MIN_FULL_PREVIEW_EDGE)
    }
}

/// Best embedded preview for display, plus the EXIF orientation still to apply.
pub fn decode_raw_preview(path: &Path, target_edge: u32) -> Result<(Rgba, u8), DecodeError> {
    let needed = needed_edge(target_edge);

    if let Ok(meta) = exif::open_path(path)
        && let Some(data) = exif::largest_jpeg_preview(&meta, needed)
        && let Ok(img) = jpeg::decode_jpeg(&data, target_edge)
    {
        return Ok((img, exif::orientation(&meta)));
    }
    isolated(
        || helper::preview_args(path, target_edge),
        helper::PREVIEW_TIMEOUT,
        || libraw_preview(path, target_edge),
    )
}

/// Full-resolution demosaic (slow: 0.5–2 s). Upright.
pub fn decode_raw_full(path: &Path) -> Result<Rgba, DecodeError> {
    isolated(
        || helper::full_args(path),
        helper::FULL_TIMEOUT,
        || libraw_full(path),
    )
    .map(|(img, _)| img)
}

/// Develops `raw` at full resolution to a 16-bit sRGB TIFF at `tiff` (slow: a few seconds),
/// in the helper process. `tiff` is written under a temporary name, then renamed, so it is
/// never left half written.
#[cfg(not(test))]
pub fn develop_tiff(raw: &Path, tiff: &Path) -> Result<(), DecodeError> {
    match helper::current_program() {
        Ok(program) => {
            match helper::run_helper_to_file(
                &program,
                &helper::tiff_args(raw, tiff),
                helper::TIFF_TIMEOUT,
            ) {
                Err(DecodeError::Io(e)) => {
                    eprintln!("RAW decoder helper unavailable ({e}); developing in-process");
                    libraw_develop_tiff(raw, tiff)
                }
                other => other,
            }
        }
        Err(e) => {
            eprintln!("RAW decoder helper unavailable ({e}); developing in-process");
            libraw_develop_tiff(raw, tiff)
        }
    }
}

#[cfg(test)]
pub fn develop_tiff(raw: &Path, tiff: &Path) -> Result<(), DecodeError> {
    libraw_develop_tiff(raw, tiff)
}

/// The LibRaw part of `develop_tiff`. Runs inside the helper process.
pub fn libraw_develop_tiff(raw: &Path, tiff: &Path) -> Result<(), DecodeError> {
    let image = Raw::open(raw)?.decode16()?;
    write_tiff16(&image, tiff)
}

/// Writes a 16-bit RGB TIFF, under a temporary name first.
fn write_tiff16(image: &Rgb16, path: &Path) -> Result<(), DecodeError> {
    use image::ImageEncoder;
    use std::io::Write;

    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".part");
    let temporary = std::path::PathBuf::from(temporary);
    let write = || -> Result<(), DecodeError> {
        let bytes: Vec<u8> = image.data.iter().flat_map(|v| v.to_ne_bytes()).collect();
        let mut file = std::io::BufWriter::new(std::fs::File::create(&temporary)?);
        image::codecs::tiff::TiffEncoder::new(&mut file)
            .write_image(
                &bytes,
                image.width,
                image.height,
                image::ExtendedColorType::Rgb16,
            )
            .map_err(|e| DecodeError::Image(e.to_string()))?;
        file.flush()?;
        file.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        std::fs::rename(&temporary, path)?;
        Ok(())
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })
}

/// Runs a LibRaw decode in a helper process (see `helper`), so a crash inside LibRaw cannot
/// take the app down. Unit tests run it in-process: the test binary cannot act as the helper.
/// If the helper cannot be started at all (e.g. the binary was replaced on disk), it falls
/// back to decoding in-process rather than failing every RAW.
#[cfg(not(test))]
fn isolated(
    args: impl FnOnce() -> Vec<std::ffi::OsString>,
    timeout: std::time::Duration,
    in_process: impl FnOnce() -> Result<(Rgba, u8), DecodeError>,
) -> Result<(Rgba, u8), DecodeError> {
    match helper::current_program() {
        Ok(program) => match helper::run_helper(&program, &args(), timeout) {
            Err(DecodeError::Io(e)) => {
                eprintln!("RAW decoder helper unavailable ({e}); decoding in-process");
                in_process()
            }
            other => other,
        },
        Err(e) => {
            eprintln!("RAW decoder helper unavailable ({e}); decoding in-process");
            in_process()
        }
    }
}

#[cfg(test)]
fn isolated(
    _args: impl FnOnce() -> Vec<std::ffi::OsString>,
    _timeout: std::time::Duration,
    in_process: impl FnOnce() -> Result<(Rgba, u8), DecodeError>,
) -> Result<(Rgba, u8), DecodeError> {
    in_process()
}

/// The LibRaw part of `decode_raw_preview`: the embedded thumbnail if big enough, else a
/// half-size demosaic. Runs inside the helper process.
pub fn libraw_preview(path: &Path, target_edge: u32) -> Result<(Rgba, u8), DecodeError> {
    let needed = needed_edge(target_edge);
    let mut raw = Raw::open(path)?;
    let orientation = flip_to_orientation(raw.flip());
    if let Ok(Some(data)) = raw.thumbnail_jpeg() {
        let big_enough = jpeg::dimensions(&data).is_some_and(|(w, h)| w.max(h) >= needed);
        if big_enough && let Ok(img) = jpeg::decode_jpeg(&data, target_edge) {
            return Ok((img, orientation));
        }
    }
    Ok((raw.decode(true)?, 1))
}

/// Full-resolution LibRaw demosaic, already upright. Runs inside the helper process.
pub fn libraw_full(path: &Path) -> Result<(Rgba, u8), DecodeError> {
    Ok((Raw::open(path)?.decode(false)?, 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::FileKind;
    use std::path::PathBuf;

    /// RAW samples come from $PB_RAW_SAMPLES (a folder of your own RAW files).
    /// Without it these tests are skipped, loudly.
    fn samples() -> Vec<PathBuf> {
        let Ok(dir) = std::env::var("PB_RAW_SAMPLES") else {
            eprintln!("PB_RAW_SAMPLES not set: skipping RAW sample tests");
            return Vec::new();
        };
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| FileKind::from_path(p) == Some(FileKind::Raw))
            .collect()
    }

    #[test]
    fn a_tiff16_is_written_whole_and_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("IMG_1.CR3.tif");
        let image = Rgb16 {
            width: 2,
            height: 1,
            data: vec![0, 1000, 65535, 300, 40000, 7],
        };
        write_tiff16(&image, &path).unwrap();
        let back = image::open(&path).unwrap().into_rgb16();
        assert_eq!(back.dimensions(), (2, 1));
        assert_eq!(back.into_raw(), image.data);
        // No temporary file is left behind.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn samples_develop_to_tiff16() {
        let dir = tempfile::tempdir().unwrap();
        for raw in samples() {
            let tiff = dir.path().join("out.tif");
            develop_tiff(&raw, &tiff).unwrap_or_else(|e| panic!("{}: {e}", raw.display()));
            let back = image::open(&tiff).unwrap();
            assert_eq!(back.color(), image::ColorType::Rgb16, "{}", raw.display());
        }
    }

    #[test]
    fn needed_edge_rules() {
        assert_eq!(needed_edge(256), 256);
        assert_eq!(needed_edge(3840), 1024);
        assert_eq!(needed_edge(0), 1024);
    }

    #[test]
    fn previews_every_sample() {
        for p in samples() {
            let (img, orientation) =
                decode_raw_preview(&p, 256).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            assert!(
                img.long_edge() >= 256,
                "{}: {}x{}",
                p.display(),
                img.width,
                img.height
            );
            assert!((1..=8).contains(&orientation));
        }
    }

    #[test]
    fn full_decodes_every_sample() {
        for p in samples() {
            let img = decode_raw_full(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            assert!(img.long_edge() > 1000, "{}", p.display());
        }
    }
}
