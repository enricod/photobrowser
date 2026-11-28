use std::ffi::{CStr, CString};
use std::os::raw::c_int;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::decode::Rgba;

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    unsafe_op_in_unsafe_fn,
    clippy::all
)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/libraw_bindings.rs"));
}

#[derive(Debug, thiserror::Error)]
pub enum LibRawError {
    #[error("LibRaw could not be initialised")]
    Init,
    #[error("path contains a NUL byte")]
    BadPath,
    #[error("{0}")]
    Code(String),
    #[error("unexpected LibRaw output format")]
    Format,
}

fn check(code: c_int) -> Result<(), LibRawError> {
    if code == 0 {
        return Ok(());
    }
    let msg = unsafe { CStr::from_ptr(sys::libraw_strerror(code)) };
    Err(LibRawError::Code(msg.to_string_lossy().into_owned()))
}

/// LibRaw `sizes.flip` → EXIF orientation. LibRaw derives `flip` from the EXIF orientation as
/// `"50132467"[orientation & 7]`; this is the inverse, mirrored orientations (2, 4, 5, 7)
/// included. Unknown values count as upright.
pub fn flip_to_orientation(flip: i32) -> u8 {
    match flip {
        1 => 2,
        2 => 4,
        3 => 3,
        4 => 5,
        5 => 8,
        6 => 6,
        7 => 7,
        _ => 1,
    }
}

/// An opened RAW file. Not shared between threads; moved into a worker is fine.
pub struct Raw {
    ptr: *mut sys::libraw_data_t,
}

// SAFETY: the handle is owned exclusively; libraw_r has no global mutable state.
unsafe impl Send for Raw {}

struct MemImage(*mut sys::libraw_processed_image_t);

impl Drop for MemImage {
    fn drop(&mut self) {
        unsafe { sys::libraw_dcraw_clear_mem(self.0) }
    }
}

impl Raw {
    pub fn open(path: &Path) -> Result<Raw, LibRawError> {
        let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| LibRawError::BadPath)?;
        let ptr = unsafe { sys::libraw_init(0) };
        if ptr.is_null() {
            return Err(LibRawError::Init);
        }
        let raw = Raw { ptr };
        check(unsafe { sys::libraw_open_file(raw.ptr, c_path.as_ptr()) })?;
        Ok(raw)
    }

    pub fn flip(&self) -> i32 {
        unsafe { (*self.ptr).sizes.flip }
    }

    /// The camera's embedded JPEG thumbnail, if it is a JPEG. Not rotated.
    pub fn thumbnail_jpeg(&mut self) -> Result<Option<Vec<u8>>, LibRawError> {
        unsafe {
            check(sys::libraw_unpack_thumb(self.ptr))?;
            let mut err: c_int = 0;
            let img = sys::libraw_dcraw_make_mem_thumb(self.ptr, &mut err);
            if img.is_null() {
                return Err(check(err).err().unwrap_or(LibRawError::Format));
            }
            let img = MemImage(img);
            // Read scalar header fields by value through the raw pointer, never
            // through a `&libraw_processed_image_t` reference: `data` below is
            // bindgen's `[u8; 1]` stand-in for the C flexible array member
            // `data[1]`, and a reference only has provenance over the struct's
            // nominal (1-byte-data) size.
            let type_ = std::ptr::addr_of!((*img.0).type_).read();
            let data_size = std::ptr::addr_of!((*img.0).data_size).read();
            if type_ != sys::LibRaw_image_formats_LIBRAW_IMAGE_JPEG {
                return Ok(None);
            }
            // SAFETY: `data_ptr` is derived from the raw allocation pointer `img.0`
            // (via `addr_of!`, not through a reference), so it keeps provenance over
            // the whole allocation made by libraw_dcraw_make_mem_thumb, which is
            // `data_size` bytes long starting at the `data` field.
            let data_ptr = std::ptr::addr_of!((*img.0).data) as *const u8;
            let data = std::slice::from_raw_parts(data_ptr, data_size as usize);
            Ok(Some(data.to_vec()))
        }
    }

    /// Demosaics the sensor data to 8-bit sRGB. Output is already upright.
    pub fn decode(self, half_size: bool) -> Result<Rgba, LibRawError> {
        let (w, h, rgb) = self.process(half_size, 8)?;
        let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
        for px in rgb.as_chunks::<3>().0 {
            rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
        Ok(Rgba::new(w, h, rgba))
    }

    /// Demosaics the sensor data at full size to 16-bit RGB, with the sRGB transfer curve
    /// (not LibRaw's default BT.709 one): an image to edit further. Output is already
    /// upright.
    pub fn decode16(self) -> Result<Rgb16, LibRawError> {
        unsafe {
            let params = &mut (*self.ptr).params;
            params.gamm[0] = 1.0 / 2.4;
            params.gamm[1] = 12.92;
        }
        let (width, height, bytes) = self.process(false, 16)?;
        let data = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_ne_bytes(*b))
            .collect();
        Ok(Rgb16 {
            width,
            height,
            data,
        })
    }

    /// Demosaics with the camera's white balance and returns width, height and the
    /// interleaved RGB samples, `bits` (8 or 16) per sample in native byte order.
    fn process(self, half_size: bool, bits: u16) -> Result<(u32, u32, Vec<u8>), LibRawError> {
        unsafe {
            let params = &mut (*self.ptr).params;
            params.half_size = half_size as _;
            params.use_camera_wb = 1;
            params.output_bps = bits as _;
            check(sys::libraw_unpack(self.ptr))?;
            check(sys::libraw_dcraw_process(self.ptr))?;
            let mut err: c_int = 0;
            let img = sys::libraw_dcraw_make_mem_image(self.ptr, &mut err);
            if img.is_null() {
                return Err(check(err).err().unwrap_or(LibRawError::Format));
            }
            let img = MemImage(img);
            // Read scalar header fields by value through the raw pointer, never
            // through a `&libraw_processed_image_t` reference: `data` below is
            // bindgen's `[u8; 1]` stand-in for the C flexible array member
            // `data[1]`, and a reference only has provenance over the struct's
            // nominal (1-byte-data) size.
            let type_ = std::ptr::addr_of!((*img.0).type_).read();
            let colors = std::ptr::addr_of!((*img.0).colors).read();
            let out_bits = std::ptr::addr_of!((*img.0).bits).read();
            if type_ != sys::LibRaw_image_formats_LIBRAW_IMAGE_BITMAP
                || colors != 3
                || out_bits != bits
            {
                return Err(LibRawError::Format);
            }
            let width = std::ptr::addr_of!((*img.0).width).read();
            let height = std::ptr::addr_of!((*img.0).height).read();
            let data_size = std::ptr::addr_of!((*img.0).data_size).read();
            let (w, h) = (width as u32, height as u32);
            if data_size as usize != w as usize * h as usize * 3 * usize::from(bits / 8) {
                return Err(LibRawError::Format);
            }
            // SAFETY: `data_ptr` is derived from the raw allocation pointer `img.0`
            // (via `addr_of!`, not through a reference), so it keeps provenance over
            // the whole allocation made by libraw_dcraw_make_mem_image, which is
            // `data_size` bytes long starting at the `data` field.
            let data_ptr = std::ptr::addr_of!((*img.0).data) as *const u8;
            let data = std::slice::from_raw_parts(data_ptr, data_size as usize);
            Ok((w, h, data.to_vec()))
        }
    }
}

/// A 16-bit RGB image: three samples per pixel, row by row.
pub struct Rgb16 {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u16>,
}

impl Drop for Raw {
    fn drop(&mut self) {
        unsafe { sys::libraw_close(self.ptr) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_flip_to_exif_orientation() {
        let expected = [
            (0, 1),
            (1, 2),
            (2, 4),
            (3, 3),
            (4, 5),
            (5, 8),
            (6, 6),
            (7, 7),
        ];
        for (flip, orientation) in expected {
            assert_eq!(flip_to_orientation(flip), orientation, "flip {flip}");
        }
        assert_eq!(flip_to_orientation(-1), 1);
        assert_eq!(flip_to_orientation(8), 1);
    }

    /// Round-trips every EXIF orientation through LibRaw's own EXIF → flip formula.
    #[test]
    fn inverts_libraw_flip_formula() {
        for orientation in 1u8..=8 {
            let flip = (b"50132467"[usize::from(orientation & 7)] - b'0') as i32;
            assert_eq!(flip_to_orientation(flip), orientation, "EXIF {orientation}");
        }
    }

    #[test]
    fn missing_file_is_error() {
        assert!(Raw::open(Path::new("/definitely/missing.cr3")).is_err());
    }

    #[test]
    fn non_raw_file_is_error() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.jpg");
        crate::testutil::write_jpeg(&p, 16, 16, [0, 0, 0]);
        assert!(Raw::open(&p).and_then(|r| r.decode(true)).is_err());
    }
}
