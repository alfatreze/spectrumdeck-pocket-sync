//! Same-name cover image discovery, aspect-preserved resizing, 224-color Median-Cut +
//! Floyd-Steinberg quantization, and `SDEKART1` v1.1 encoding/decoding.

use crate::library::{
    ART_GLOBAL_PAL_BYTES, ART_HEADER_BYTES, MAX_CATALOG_BYTES, MEDIA_ROOT, Result, TILE_HEADER_BYTES,
    TILE_V10_BYTES, TILE_V11_BYTES, io_err, need, safe,
};
use image::{ImageFormat, imageops::FilterType};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub const MAX_COVER_W: u32 = 80;
pub const MAX_COVER_H: u32 = 104;
pub const TILE_PIXEL_AREA: usize = 8320;
pub const COVER_PALETTE_BYTES: usize = 672;
pub const MAX_COVER_FILE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_SOURCE_DIM: u32 = 4096;

/// Canonical UI palette entries `0..11` matching `src/companion/sd_gfx.c` & `tools/build_library_fixture.py`.
pub const UI_COLORS_RGB: [[u8; 3]; 12] = [
    [0x10, 0x10, 0x10], // 0: ink background
    [0xF5, 0xF3, 0xE8], // 1: cream paper
    [0xB7, 0xB7, 0xAA], // 2: muted label
    [0xFF, 0x51, 0x4B], // 3: SpectrumDeck red
    [0xEF, 0xD3, 0x47], // 4: yellow
    [0x57, 0xB8, 0x79], // 5: green
    [0x48, 0xBB, 0xCE], // 6: cyan
    [0x5D, 0x8F, 0xDB], // 7: blue
    [0x1C, 0x1C, 0x1E], // 8: elevated dark panel
    [0x3A, 0x3A, 0x3C], // 9: hairline divider
    [0xD2, 0xCE, 0xC2], // 10: light divider on paper
    [0x5C, 0x5C, 0x56], // 11: subtle dark text on paper
];

const COVER_EXTS: &[&str] = &["png", "jpg", "jpeg", "bmp", "scr"];
const COVER_SUBDIRS: &[&str] = &["covers", "art", "media"];

const ZX_NORMAL: [[u8; 3]; 8] = [
    [0x00, 0x00, 0x00],
    [0x00, 0x00, 0xD7],
    [0xD7, 0x00, 0x00],
    [0xD7, 0x00, 0xD7],
    [0x00, 0xD7, 0x00],
    [0x00, 0xD7, 0xD7],
    [0xD7, 0xD7, 0x00],
    [0xD7, 0xD7, 0xD7],
];
const ZX_BRIGHT: [[u8; 3]; 8] = [
    [0x00, 0x00, 0x00],
    [0x00, 0x00, 0xFF],
    [0xFF, 0x00, 0x00],
    [0xFF, 0x00, 0xFF],
    [0x00, 0xFF, 0x00],
    [0x00, 0xFF, 0xFF],
    [0xFF, 0xFF, 0x00],
    [0xFF, 0xFF, 0xFF],
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoverTile {
    pub width: u16,
    pub height: u16,
    pub pal672: Vec<u8>,
    pub pixels: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedArtwork {
    pub minor: u16,
    pub ui_palette_768: Vec<u8>,
    pub tiles: Vec<CoverTile>,
}

pub fn ui_base_palette_768() -> Vec<u8> {
    let mut pal = vec![0u8; ART_GLOBAL_PAL_BYTES];
    for (i, rgb) in UI_COLORS_RGB.iter().enumerate() {
        pal[i * 3..i * 3 + 3].copy_from_slice(rgb);
    }
    pal
}

pub fn is_cover_ext(ext: &str) -> bool {
    COVER_EXTS.contains(&ext.to_ascii_lowercase().as_str())
}

fn u16at(data: &[u8], at: usize) -> usize {
    u16::from_le_bytes(data[at..at + 2].try_into().unwrap()) as usize
}

fn u32at(data: &[u8], at: usize) -> usize {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize
}

fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// Decodes and validates a `SDEKART1` v1.0 or v1.1 container, normalizing tiles to v1.1 `CoverTile`s.
pub fn decode_artwork(data: &[u8]) -> Result<DecodedArtwork> {
    need(
        data.len() >= ART_HEADER_BYTES + ART_GLOBAL_PAL_BYTES && data.len() <= MAX_CATALOG_BYTES,
        "artwork length",
    )?;
    need(&data[..8] == b"SDEKART1", "bad artwork magic")?;
    let major = u16at(data, 8);
    let minor = u16at(data, 10) as u16;
    let w = u16at(data, 12);
    let h = u16at(data, 14);
    let stride = u16at(data, 16);
    let colors = u16at(data, 18);
    let pv = u32at(data, 20);
    let count = u32at(data, 24);
    let total = u32at(data, 28);
    let payload_crc = u32at(data, 32) as u32;
    let header_crc = u32at(data, 36) as u32;

    need(
        major == 1 && w == 80 && h == 104 && stride == 80 && colors == 256,
        "unsupported artwork geometry",
    )?;
    need(
        (minor == 0 && pv == 1) || (minor == 1 && pv == 2),
        "unsupported artwork version",
    )?;
    let tile_stride = if minor == 1 {
        TILE_V11_BYTES
    } else {
        TILE_V10_BYTES
    };
    need(
        total == data.len()
            && count <= 100_000
            && total == ART_HEADER_BYTES + ART_GLOBAL_PAL_BYTES + count * tile_stride,
        "artwork bounds mismatch",
    )?;

    let mut header = data[..ART_HEADER_BYTES].to_vec();
    header[36..40].fill(0);
    need(
        crc32fast::hash(&header) == header_crc
            && crc32fast::hash(&data[ART_HEADER_BYTES..]) == payload_crc,
        "artwork CRC mismatch",
    )?;

    let ui_palette_768 = data[ART_HEADER_BYTES..ART_HEADER_BYTES + ART_GLOBAL_PAL_BYTES].to_vec();
    let v10_pal672 = &ui_palette_768[32 * 3..256 * 3];
    let mut tiles = Vec::with_capacity(count);

    for i in 0..count {
        let offset = ART_HEADER_BYTES + ART_GLOBAL_PAL_BYTES + i * tile_stride;
        need(&data[offset..offset + 4] == b"TILE", "bad tile magic")?;
        let tw = u16at(data, offset + 4) as u16;
        let th = u16at(data, offset + 6) as u16;
        let ts = u16at(data, offset + 8) as u16;
        let flags = u16at(data, offset + 10) as u16;
        let tile_crc = u32at(data, offset + 12) as u32;
        let body = &data[offset + TILE_HEADER_BYTES..offset + tile_stride];
        need(crc32fast::hash(body) == tile_crc, "tile CRC mismatch")?;

        if minor == 0 {
            need(
                tw == 80 && th == 104 && ts == 80 && flags == 0,
                "invalid v1.0 tile header",
            )?;
            let mut pixels = body.to_vec();
            for p in &mut pixels {
                if *p < 32 {
                    *p = 32;
                }
            }
            tiles.push(CoverTile {
                width: 80,
                height: 104,
                pal672: v10_pal672.to_vec(),
                pixels,
            });
        } else {
            need(
                (1..=80).contains(&tw) && (1..=104).contains(&th) && ts == tw && flags == 1,
                "invalid v1.1 tile header",
            )?;
            let pal672 = body[..COVER_PALETTE_BYTES].to_vec();
            let pix_len = (tw as usize) * (th as usize);
            let pixels = body[COVER_PALETTE_BYTES..COVER_PALETTE_BYTES + pix_len].to_vec();
            need(
                pixels.iter().all(|&b| b >= 32),
                "reserved UI palette index in cover",
            )?;
            need(
                body[COVER_PALETTE_BYTES + pix_len..].iter().all(|&b| b == 0),
                "nonzero tile padding",
            )?;
            tiles.push(CoverTile {
                width: tw,
                height: th,
                pal672,
                pixels,
            });
        }
    }

    Ok(DecodedArtwork {
        minor,
        ui_palette_768,
        tiles,
    })
}

/// Encodes `SDEKART1` v1.1 artwork container with per-cover 672-byte palettes (`32..255`).
pub fn encode_artwork_v11(ui_palette_768: &[u8], tiles: &[CoverTile]) -> Result<Vec<u8>> {
    need(
        ui_palette_768.len() == ART_GLOBAL_PAL_BYTES,
        "invalid base UI palette length",
    )?;
    let total = ART_HEADER_BYTES + ART_GLOBAL_PAL_BYTES + tiles.len() * TILE_V11_BYTES;
    need(total <= MAX_CATALOG_BYTES, "artwork exceeds 64 MiB")?;

    let mut payload = Vec::with_capacity(ART_GLOBAL_PAL_BYTES + tiles.len() * TILE_V11_BYTES);
    payload.extend_from_slice(ui_palette_768);

    for tile in tiles {
        need(
            (1..=80).contains(&tile.width)
                && (1..=104).contains(&tile.height)
                && tile.pal672.len() == COVER_PALETTE_BYTES
                && tile.pixels.len() == (tile.width as usize) * (tile.height as usize),
            "invalid tile dimensions or palette",
        )?;
        need(
            tile.pixels.iter().all(|&b| b >= 32),
            "cover pixel uses reserved UI index (<32)",
        )?;

        let mut body = vec![0u8; COVER_PALETTE_BYTES + TILE_PIXEL_AREA];
        body[..COVER_PALETTE_BYTES].copy_from_slice(&tile.pal672);
        body[COVER_PALETTE_BYTES..COVER_PALETTE_BYTES + tile.pixels.len()]
            .copy_from_slice(&tile.pixels);

        let mut hdr = [0u8; TILE_HEADER_BYTES];
        hdr[..4].copy_from_slice(b"TILE");
        put16(&mut hdr, 4, tile.width);
        put16(&mut hdr, 6, tile.height);
        put16(&mut hdr, 8, tile.width);
        put16(&mut hdr, 10, 1);
        put32(&mut hdr, 12, crc32fast::hash(&body));
        payload.extend_from_slice(&hdr);
        payload.extend_from_slice(&body);
    }

    let mut out = vec![0u8; ART_HEADER_BYTES];
    out[..8].copy_from_slice(b"SDEKART1");
    put16(&mut out, 8, 1);
    put16(&mut out, 10, 1);
    put16(&mut out, 12, 80);
    put16(&mut out, 14, 104);
    put16(&mut out, 16, 80);
    put16(&mut out, 18, 256);
    put32(&mut out, 20, 2);
    put32(&mut out, 24, tiles.len() as u32);
    put32(&mut out, 28, total as u32);
    put32(&mut out, 32, crc32fast::hash(&payload));
    let header_crc = crc32fast::hash(&out);
    put32(&mut out, 36, header_crc);
    out.extend_from_slice(&payload);
    Ok(out)
}

fn find_matching_in_dir(dir: &Path, stem: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut matches = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_symlink() || !meta.is_file() || meta.len() == 0 || meta.len() > MAX_COVER_FILE_BYTES
        {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if fname.starts_with("._") {
            continue;
        }
        let Some(fstem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if let Some(prio) = COVER_EXTS.iter().position(|&e| e == ext)
            && fstem.eq_ignore_ascii_case(stem)
        {
            matches.push((prio, fname.to_string(), path));
        }
    }
    matches.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    matches.into_iter().next().map(|(_, _, p)| p)
}

/// Finds a same-name cover image on the SD card for a `common`-relative ROM path.
/// Searches alongside the ROM, in `<rom_dir>/{covers,art,media}/`, and in `Assets/spectrumdeck/common/{covers,art,media}/`.
/// Returns the card-relative path (under `pocket/`).
pub fn find_cover_for_media(pocket: &Path, common_rel: &str) -> Option<String> {
    let common_root = safe(pocket, MEDIA_ROOT).ok()?;
    if !common_root.is_dir() {
        return None;
    }
    let rel_path = Path::new(common_rel);
    let stem = rel_path.file_stem()?.to_str()?;
    let rel_parent = rel_path.parent().unwrap_or_else(|| Path::new(""));
    let rom_dir = if rel_parent.as_os_str().is_empty() {
        common_root.clone()
    } else {
        common_root.join(rel_parent)
    };

    let mut candidate_dirs = Vec::new();
    candidate_dirs.push(rom_dir.clone());
    for sub in COVER_SUBDIRS {
        candidate_dirs.push(rom_dir.join(sub));
    }
    for sub in COVER_SUBDIRS {
        if !rel_parent.as_os_str().is_empty() {
            candidate_dirs.push(common_root.join(sub).join(rel_parent));
        }
        candidate_dirs.push(common_root.join(sub));
    }

    for dir in candidate_dirs {
        if !dir.is_dir() {
            continue;
        }
        if let Some(found) = find_matching_in_dir(&dir, stem)
            && let Ok(rel) = found.strip_prefix(pocket)
            && let Some(rel_str) = rel.to_str()
        {
            return Some(rel_str.replace('\\', "/"));
        }
    }
    None
}

fn decode_scr_rgb(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    need(bytes.len() == 6912, "expected 6912-byte .scr")?;
    let mut rgb = vec![0u8; 256 * 192 * 3];
    for y in 0..192usize {
        let row_off = ((y & 0xC0) << 5) | ((y & 0x07) << 8) | ((y & 0x38) << 2);
        let attr_row = 6144 + (y >> 3) * 32;
        for x_byte in 0..32usize {
            let pix_byte = bytes[row_off + x_byte];
            let attr = bytes[attr_row + x_byte];
            let pal = if (attr & 0x40) != 0 {
                &ZX_BRIGHT
            } else {
                &ZX_NORMAL
            };
            let ink = pal[(attr & 0x07) as usize];
            let paper = pal[((attr >> 3) & 0x07) as usize];
            let x0 = x_byte * 8;
            for bit in 0..8usize {
                let col = if (pix_byte & (0x80 >> bit)) != 0 {
                    ink
                } else {
                    paper
                };
                let idx = (y * 256 + x0 + bit) * 3;
                rgb[idx..idx + 3].copy_from_slice(&col);
            }
        }
    }
    Ok((256, 192, rgb))
}

#[derive(Clone, Copy)]
struct ColorBin {
    r: u8,
    g: u8,
    b: u8,
    count: u32,
}

fn median_cut_224(rgb: &[u8]) -> Vec<[u8; 3]> {
    let mut hist: BTreeMap<[u8; 3], u32> = BTreeMap::new();
    for px in rgb.chunks_exact(3) {
        *hist.entry([px[0], px[1], px[2]]).or_insert(0) += 1;
    }
    if hist.len() <= 224 {
        return hist.into_keys().collect();
    }

    let bins: Vec<ColorBin> = hist
        .into_iter()
        .map(|([r, g, b], count)| ColorBin { r, g, b, count })
        .collect();

    struct CutBox {
        items: Vec<ColorBin>,
        total_count: u64,
        axis: usize,
        score: u64,
    }

    fn make_box(items: Vec<ColorBin>) -> CutBox {
        let mut min_c = [255u8; 3];
        let mut max_c = [0u8; 3];
        let mut total_count = 0u64;
        for b in &items {
            min_c[0] = min_c[0].min(b.r);
            min_c[1] = min_c[1].min(b.g);
            min_c[2] = min_c[2].min(b.b);
            max_c[0] = max_c[0].max(b.r);
            max_c[1] = max_c[1].max(b.g);
            max_c[2] = max_c[2].max(b.b);
            total_count += u64::from(b.count);
        }
        let ranges = [
            max_c[0] - min_c[0],
            max_c[1] - min_c[1],
            max_c[2] - min_c[2],
        ];
        let mut axis = 0usize;
        if ranges[1] > ranges[axis] {
            axis = 1;
        }
        if ranges[2] > ranges[axis] {
            axis = 2;
        }
        let score = if items.len() > 1 {
            u64::from(ranges[axis]).saturating_mul(total_count)
        } else {
            0
        };
        CutBox {
            items,
            total_count,
            axis,
            score,
        }
    }

    let mut boxes = vec![make_box(bins)];
    while boxes.len() < 224 {
        let Some((best_idx, _)) = boxes
            .iter()
            .enumerate()
            .filter(|(_, b)| b.items.len() > 1 && b.score > 0)
            .max_by_key(|(_, b)| b.score)
        else {
            break;
        };
        let mut chosen = boxes.swap_remove(best_idx);
        let axis = chosen.axis;
        chosen.items.sort_by_key(|c| match axis {
            0 => (c.r, c.g, c.b),
            1 => (c.g, c.r, c.b),
            _ => (c.b, c.r, c.g),
        });
        let half = chosen.total_count / 2;
        let mut acc = 0u64;
        let mut split_at = 1usize;
        for (i, item) in chosen.items.iter().enumerate() {
            acc += u64::from(item.count);
            if acc >= half && i + 1 < chosen.items.len() {
                split_at = (i + 1).max(1);
                break;
            }
        }
        let right = chosen.items.split_off(split_at);
        boxes.push(make_box(chosen.items));
        boxes.push(make_box(right));
    }

    boxes
        .into_iter()
        .map(|b| {
            let (mut sr, mut sg, mut sb, mut n) = (0u64, 0u64, 0u64, 0u64);
            for item in b.items {
                let w = u64::from(item.count);
                sr += u64::from(item.r) * w;
                sg += u64::from(item.g) * w;
                sb += u64::from(item.b) * w;
                n += w;
            }
            if n == 0 {
                [0, 0, 0]
            } else {
                [
                    ((sr + n / 2) / n) as u8,
                    ((sg + n / 2) / n) as u8,
                    ((sb + n / 2) / n) as u8,
                ]
            }
        })
        .collect()
}

fn quantize_rgb_floyd_steinberg(w: u16, h: u16, rgb: &[u8]) -> CoverTile {
    let palette = median_cut_224(rgb);
    let mut pal672 = vec![0u8; COVER_PALETTE_BYTES];
    for (i, c) in palette.iter().take(224).enumerate() {
        pal672[i * 3..i * 3 + 3].copy_from_slice(c);
    }

    let wi = w as usize;
    let hi = h as usize;
    let mut buf: Vec<[f32; 3]> = rgb
        .chunks_exact(3)
        .map(|p| [f32::from(p[0]), f32::from(p[1]), f32::from(p[2])])
        .collect();
    let mut pixels = vec![32u8; wi * hi];

    for y in 0..hi {
        for x in 0..wi {
            let idx = y * wi + x;
            let r = buf[idx][0].clamp(0.0, 255.0);
            let g = buf[idx][1].clamp(0.0, 255.0);
            let b = buf[idx][2].clamp(0.0, 255.0);

            let mut best_i = 0usize;
            let mut best_d = f32::MAX;
            for (pi, &[pr, pg, pb]) in palette.iter().enumerate() {
                let dr = r - f32::from(pr);
                let dg = g - f32::from(pg);
                let db = b - f32::from(pb);
                let d = dr * dr + dg * dg + db * db;
                if d < best_d {
                    best_d = d;
                    best_i = pi;
                    if d == 0.0 {
                        break;
                    }
                }
            }

            pixels[idx] = 32u8 + best_i as u8;
            let chosen = palette[best_i];
            let err = [
                r - f32::from(chosen[0]),
                g - f32::from(chosen[1]),
                b - f32::from(chosen[2]),
            ];

            let mut add_err = |nx: usize, ny: usize, factor: f32| {
                let nidx = ny * wi + nx;
                buf[nidx][0] += err[0] * factor;
                buf[nidx][1] += err[1] * factor;
                buf[nidx][2] += err[2] * factor;
            };
            if x + 1 < wi {
                add_err(x + 1, y, 7.0 / 16.0);
            }
            if y + 1 < hi {
                if x > 0 {
                    add_err(x - 1, y + 1, 3.0 / 16.0);
                }
                add_err(x, y + 1, 5.0 / 16.0);
                if x + 1 < wi {
                    add_err(x + 1, y + 1, 1.0 / 16.0);
                }
            }
        }
    }

    CoverTile {
        width: w,
        height: h,
        pal672,
        pixels,
    }
}

/// Converts raw image bytes (`.png`, `.jpg`/`.jpeg`, `.bmp`, or 6912-byte `.scr`) into an
/// aspect-preserved `<= 80x104` `SDEKART1` v1.1 `CoverTile` using palette slots `32..255`.
pub fn convert_cover_bytes(bytes: &[u8], ext_hint: &str) -> Result<CoverTile> {
    need(
        !bytes.is_empty() && bytes.len() as u64 <= MAX_COVER_FILE_BYTES,
        "cover file empty or > 16 MiB",
    )?;
    let ext = ext_hint.to_ascii_lowercase();
    let img = if ext == "scr" {
        let (w, h, rgb) = decode_scr_rgb(bytes)?;
        image::RgbImage::from_raw(w, h, rgb).ok_or("invalid .scr image buffer")?
    } else {
        let format = match ext.as_str() {
            "png" => Some(ImageFormat::Png),
            "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
            "bmp" => Some(ImageFormat::Bmp),
            _ => image::guess_format(bytes).ok(),
        };
        let dyn_img = match format {
            Some(fmt) => image::load_from_memory_with_format(bytes, fmt)
                .or_else(|_| image::load_from_memory(bytes))
                .map_err(|e| format!("cover decode error: {e}"))?,
            None => image::load_from_memory(bytes)
                .map_err(|e| format!("cover decode error: {e}"))?,
        };
        let (w, h) = (dyn_img.width(), dyn_img.height());
        need(
            w > 0 && h > 0 && w <= MAX_SOURCE_DIM && h <= MAX_SOURCE_DIM,
            "cover dimensions out of bounds",
        )?;
        dyn_img.to_rgb8()
    };

    let (w, h) = (img.width(), img.height());
    need(w > 0 && h > 0, "empty cover image")?;
    let scale = (f64::from(MAX_COVER_W) / f64::from(w))
        .min(f64::from(MAX_COVER_H) / f64::from(h));
    let tw = ((f64::from(w) * scale + 0.5) as u32).clamp(1, MAX_COVER_W);
    let th = ((f64::from(h) * scale + 0.5) as u32).clamp(1, MAX_COVER_H);
    let resized = if (w, h) != (tw, th) {
        image::imageops::resize(&img, tw, th, FilterType::Lanczos3)
    } else {
        img
    };
    Ok(quantize_rgb_floyd_steinberg(
        tw as u16,
        th as u16,
        resized.as_raw(),
    ))
}

/// Reads and converts a cover file from the SD card into a `SDEKART1` v1.1 `CoverTile`.
pub fn convert_cover_file(path: &Path) -> Result<CoverTile> {
    let meta = io_err(fs::symlink_metadata(path))?;
    need(!meta.is_symlink() && meta.is_file(), "cover is not a regular file")?;
    need(
        meta.len() > 0 && meta.len() <= MAX_COVER_FILE_BYTES,
        "cover file empty or > 16 MiB",
    )?;
    let bytes = io_err(fs::read(path))?;
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    convert_cover_bytes(&bytes, ext)
}
