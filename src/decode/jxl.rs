use std::path::Path;

use jxl_oxide::{EnumColourEncoding, JxlImage, Moxcms, RenderingIntent};

use super::{DecodeError, Rgba};

/// JPEG XL → upright sRGB RGBA8 at native size. Animated files give their first frame.
///
/// Orientation lives in the codestream and jxl-oxide applies it, so the caller must not
/// apply the EXIF orientation again.
pub fn decode_jxl(path: &Path) -> Result<Rgba, DecodeError> {
    let err = |e: Box<dyn std::error::Error + Send + Sync>| DecodeError::Jxl(e.to_string());
    let mut image = JxlImage::builder().open(path).map_err(err)?;
    image.set_cms(Moxcms);
    image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    if image.num_loaded_keyframes() == 0 {
        return Err(DecodeError::Jxl("no complete frame".into()));
    }
    let render = image.render_frame(0).map_err(err)?;

    let mut stream = render.stream();
    let (w, h, channels) = (stream.width(), stream.height(), stream.channels() as usize);
    let mut buf = vec![0u8; w as usize * h as usize * channels];
    stream.write_to_buffer(&mut buf);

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
