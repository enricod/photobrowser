# JPEG XL Support Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Photobrowser lists, thumbnails, views and filters `.jxl` files like the other still formats.

**Architecture:** A new `FileKind::Jxl`, recognised by extension in `media.rs`, routed in `decode::decode_for_display` to a new `src/decode/jxl.rs`. That module decodes with `jxl-oxide`, asks it for sRGB output, and expands any channel layout to `Rgba`. The existing `pixels::resize_to_fit` handles thumbnails and fit-to-window. JXL orientation is in the codestream and jxl-oxide applies it, so the decoder returns an upright image and EXIF orientation is never applied on top.

**Tech Stack:** Rust, `jxl-oxide 0.12` (pure Rust, MIT/Apache-2.0) with the `moxcms` feature (pure-Rust CMS for ICC-tagged files). `cjxl` (libjxl 0.13, already installed) only to make test fixtures.

**Spec:** No separate spec. The scope is set by the conversation of 2026-12-16: use jxl-oxide, read JXL alongside the existing formats, render to sRGB 8-bit, add no native dependency to the Flatpak.

## Global Constraints

- Dependency: `jxl-oxide = { version = "0.12.6", default-features = false, features = ["rayon", "moxcms"] }`. Do not enable `lcms2` (a C dependency) or `image`.
- No new system library in the Flatpak manifest. Only `build-aux/flatpak/cargo-sources.json` changes (`make flatpak-sources`).
- Output of the decoder is `Rgba` (straight RGBA8, sRGB), upright: orientation `1` is passed to `pixels::apply_orientation`.
- `.jxl` is matched case-insensitively, like the other extensions.
- JXL files count as **Other** in the type filter (`TypeFilter::Other`). The filter UI does not change.
- RAW+JXL files with the same base name are **not** paired. Pairing stays RAW+JPEG only.
- `thumbcache::CACHE_VERSION` stays `1`: no existing cached output changes.
- Decode errors map to a new `DecodeError::Jxl(String)` variant (message prefix `"JXL: "`).

## Review Focus

1. **Grayscale and alpha JXLs:** they must come out as RGBA with the right values (gray `v` → `[v,v,v,255]`), not panic on a buffer size mismatch in `Rgba::new`. Covered by Task 2: `decodes_grayscale_jxl` and `decodes_alpha_jxl`.
2. **16-bit / HDR / wide-gamut sources:** they must render as sRGB 8-bit without a crash. Covered by Task 2: `decodes_16bit_jxl` and `decodes_p3_jxl`. ICC-embedded files go through moxcms, and there is no fixture for them, because no local tool here writes an ICC-tagged input. Check one by hand in Task 3.
3. **Truncated or garbage `.jxl` files:** they must give an error tile, not a crash. Covered by Task 2: `garbage_jxl_is_error` and `truncated_jxl_is_error`.
4. **JXL transcoded from a camera JPEG**, which carries Exif orientation and capture date: it must show upright once, not rotated twice, and sort by capture date. Covered by Task 2: `jxl_orientation_applied_once`. Capture date is checked by hand in Task 3, because it relies on exiv2's BMFF support.
5. **Large JXLs (24–50 MP) opened as thumbnails:** a full decode followed by a resize is slow but must not block the UI. Decoding already runs on worker threads (`ui/state.rs:999`, `:1427`). Check the timing by hand in Task 3. Reduced-resolution decode is out of scope.

---

### Task 1: Recognise `.jxl` files

**Files:**
- Modify: `src/media.rs` (enum `FileKind`, `FileKind::from_path`)
- Modify: `src/filter.rs:53` (`TypeFilter::Other`)
- Modify: `src/decode/mod.rs` (`decode_for_display` match arm: temporary `Err`, replaced in Task 2)

**Interfaces:**
- Produces: `FileKind::Jxl`; `FileKind::from_path("x.JXL") == Some(FileKind::Jxl)`.

- [ ] **Step 1: Write the failing tests**

In the `tests` module of `src/media.rs` (create one if there isn't one):
```rust
#[test]
fn jxl_extension_is_recognised() {
    assert_eq!(FileKind::from_path(Path::new("a.jxl")), Some(FileKind::Jxl));
    assert_eq!(FileKind::from_path(Path::new("A.JXL")), Some(FileKind::Jxl));
}
```
In `src/filter.rs` tests, following the existing `TypeFilter::Other` test at line ~158: a single-file item `a.jxl` matches `TypeFilter::Other` and does not match `TypeFilter::Jpeg` or `TypeFilter::Raw`.

- [ ] **Step 2: Run them to verify they fail**

Run: `cargo test jxl`
Expected: compile error, `no variant named Jxl`.

- [ ] **Step 3: Add `Jxl` to `FileKind`, map `"jxl"` in `from_path`, add `|| has(FileKind::Jxl)` to `TypeFilter::Other`**

In `decode_for_display`, add the arm `FileKind::Jxl => return Err(DecodeError::Image("JXL not yet supported".into()))` so the match stays exhaustive until Task 2.

- [ ] **Step 4: Run the tests**

Run: `cargo test`
Expected: all pass, with no warnings from `cargo clippy --all-targets`.

- [ ] **Step 5: Commit**

```bash
git add src/media.rs src/filter.rs src/decode/mod.rs
git commit -m "Recognise .jxl files as an Other-type media kind"
```

### Task 2: Decode JXL with jxl-oxide

**Files:**
- Modify: `Cargo.toml`, `Cargo.lock`, `build-aux/flatpak/cargo-sources.json`
- Create: `src/decode/jxl.rs`
- Modify: `src/decode/mod.rs` (`pub mod jxl;`, `DecodeError::Jxl`, match arm, tests)
- Create: `tests/fixtures/jxl/{two_tone.jxl, two_tone_16bit.jxl, gray.jxl, alpha.jxl, p3_red.jxl, rot6.jxl}`

**Interfaces:**
- Consumes: `FileKind::Jxl` (Task 1).
- Produces: `pub fn decode_jxl(path: &Path) -> Result<Rgba, DecodeError>` in `src/decode/jxl.rs`. It returns an upright, sRGB, straight-alpha image at native size.

- [ ] **Step 1: Make the fixtures**

Write the PPM/PGM/PAM inputs with a throwaway `python3 -c` into the scratchpad (not the repo). Then run `cjxl <in> tests/fixtures/jxl/<out> -d 0`:
- `two_tone.jxl`: 64×32 P6, maxval 255; left half (x<32) `255,0,0`, right half `0,255,0`.
- `two_tone_16bit.jxl`: the same picture, maxval 65535.
- `gray.jxl`: 16×16 P5, every byte `100`.
- `alpha.jxl`: 16×16 P7 `TUPLTYPE RGB_ALPHA`, every pixel `0,0,255,128`.
- `p3_red.jxl`: 16×16 P6 `255,0,0`, plus the flag `-x color_space=RGB_D65_DCI_Rel_SRG`. `jxlinfo` should then print `Primaries: P3`.
- `rot6.jxl`: in a throwaway test, use `testutil::write_two_tone_jpeg(p, 64, 32)` then `testutil::set_exif(p, "Exif.Image.Orientation", "6")`. Run `cjxl rot6.jpg rot6.jxl`, which transcodes the JPEG losslessly. Check with `jxlinfo rot6.jxl` that it reports an orientation. **If cjxl does not carry the orientation over**, drop this fixture and its test, and add a note in the PR.

All of these recipes except `rot6` were tried on 2026-12-16 and work with cjxl 0.13. Each file is under 200 bytes.

- [ ] **Step 2: Write the failing tests** in `src/decode/mod.rs` `tests`, using a helper `fn fixture(name: &str) -> MediaFile` that points at `tests/fixtures/jxl/<name>` via `env!("CARGO_MANIFEST_DIR")`.

```rust
#[test] fn decodes_jxl_and_resizes() {
    let img = decode_for_display(&fixture("two_tone.jxl"), 0, Quality::High).unwrap();
    assert_eq!((img.width, img.height), (64, 32));
    assert_eq!(img.pixel(8, 16), [255, 0, 0, 255]);
    assert_eq!(img.pixel(56, 16), [0, 255, 0, 255]);
    let t = decode_for_display(&fixture("two_tone.jxl"), 32, Quality::Fast).unwrap();
    assert_eq!((t.width, t.height), (32, 16));
}
#[test] fn decodes_16bit_jxl()   { /* two_tone_16bit: pixel(8,16) == [255,0,0,255] */ }
#[test] fn decodes_grayscale_jxl() { /* gray: 16×16, pixel(5,5) == [100,100,100,255] */ }
#[test] fn decodes_alpha_jxl()   { /* alpha: pixel(5,5) == [0,0,255,128] */ }
#[test] fn decodes_p3_jxl()      { /* p3_red: Ok, pixel(5,5)[0] > 240 */ }
#[test] fn jxl_orientation_applied_once() { /* rot6: (32,64); top red, bottom green — same assertions as jpeg_orientation_is_applied */ }
#[test] fn garbage_jxl_is_error() { /* write b"garbage" to tmp a.jxl; guarded(decode_for_display(..)).is_err() */ }
#[test] fn truncated_jxl_is_error() { /* first 20 bytes of two_tone_16bit.jxl to tmp; guarded(..).is_err() */ }
```

- [ ] **Step 3: Run them to verify they fail**

Run: `cargo test jxl`
Expected: FAIL. Decoding returns `Err("JXL not yet supported")`.

- [ ] **Step 4: Add the dependency** (exact line from Global Constraints) and implement `decode_jxl` in `src/decode/jxl.rs`.

Approach, using the jxl-oxide 0.12.6 API:
1. `JxlImage::builder().open(path)`. Map errors to `DecodeError::Jxl(e.to_string())`.
2. `image.set_cms(jxl_oxide::Moxcms)`.
3. `image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative))`.
4. If `num_loaded_keyframes() == 0`, return an error. Otherwise `render_frame(0)`: animated files show their first frame.
5. `let mut stream = render.stream();` then `write_to_buffer::<u8>` into a `Vec` of length `w*h*channels`, using `stream.width()/height()/channels()`. These are post-orientation.
6. Expand the channels to RGBA8: 1→`[v,v,v,255]`, 2→`[v,v,v,a]`, 3→`[r,g,b,255]`, 4→as is. Any other count is `DecodeError::Jxl`.

In `decode_for_display`: `FileKind::Jxl => (jxl::decode_jxl(&file.path)?, 1)`. Add `#[error("JXL: {0}")] Jxl(String)` to `DecodeError`. Update the doc comment on `generic.rs` only if it now misleads.

- [ ] **Step 5: Run the tests**

Run: `cargo test && cargo clippy --all-targets`
Expected: all pass, no warnings.

- [ ] **Step 6: Regenerate the Flatpak cargo sources**

Run: `make flatpak-sources`
Expected: `build-aux/flatpak/cargo-sources.json` gains entries for `jxl-oxide`, `jxl-*` and `moxcms`. No other files change.

- [ ] **Step 7: Commit**

```bash
git add Cargo.toml Cargo.lock build-aux/flatpak/cargo-sources.json src/decode tests/fixtures/jxl
git commit -m "Decode JPEG XL with jxl-oxide, rendered to sRGB"
```

### Task 3: Check in the real app

**Files:** none, unless a problem turns up.

- [ ] **Step 1: Launch with `make run` (release build)** on a folder holding the Task 2 fixtures and at least one real photo saved as JXL. A real photo can be made with `cjxl <some camera>.jpg photo.jxl` and `cjxl <some camera>.jpg photo_lossy.jxl --lossless_jpeg=0 -d 1`. Use an ICC-tagged one too if available.
- [ ] **Step 2: Expected results.** Thumbnails appear. The viewer shows fit and 100% views. The filter "Other" shows the JXLs and "JPEG" hides them. A rating writes a `.xmp` sidecar. The info panel and sorting show the capture date for the transcoded camera JPEG (exiv2 0.28 BMFF). If the date is missing, note it in the PR as a follow-up; don't fix it here.
- [ ] **Step 3: Time a thumbnail** of a ≥24 MP JXL (log or stopwatch) and put the number in the PR. Over ~1 s per thumbnail goes in a follow-up issue about reduced-resolution (LF frame) decode.
- [ ] **Step 4: Open the PR** from a `feat/jxl` branch, with `Fixes #N` in the description if there is a GitHub issue for JXL support.
