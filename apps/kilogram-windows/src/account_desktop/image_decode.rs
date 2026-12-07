use eframe::egui::{Color32, ColorImage};
use image::{DynamicImage, GenericImageView, ImageBuffer, ImageFormat, metadata::Orientation};
use png::{BitDepth, ColorType, Decoder, Limits, Transformations};
use std::io::Cursor;
use zune_jpeg::{
    JpegDecoder, SampleRatios,
    zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
};

#[cfg(test)]
#[path = "image_decode_tests.rs"]
mod tests;

const MAX_SIDE: u32 = 4096;
const MAX_PIXELS: u32 = 4_194_304;
const MAX_BUFFER: usize = 16 * 1024 * 1024;
pub(super) const TEXTURE_SIDE: usize = 2048;
pub(super) const TEXTURE_PIXELS: usize = 2_097_152;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Problem {
    Busy,
    Unavailable,
    Unsupported,
    TooLarge,
    Damaged,
    Cancelled,
}

impl Problem {
    pub fn message(self) -> &'static str {
        match self {
            Self::Busy => "Предыдущий просмотр ещё завершается. Откройте файл чуть позже.",
            Self::Unavailable => "Проверенная локальная копия недоступна.",
            Self::Unsupported => {
                "Просмотр поддерживает статические PNG и обычные JPEG. Файл можно сохранить."
            }
            Self::TooLarge => {
                "Изображение слишком велико для просмотра. Предел — 4 МиБ, до 4096 пикселей по стороне и до 4,2 млн пикселей всего."
            }
            Self::Damaged => "Не удалось прочитать изображение. Проверьте локальную копию.",
            Self::Cancelled => "Просмотр закрыт.",
        }
    }
}

type Result<T> = std::result::Result<T, Problem>;

fn raster_bytes(width: u32, height: u32, channels: usize) -> Result<usize> {
    let pixels = width
        .checked_mul(height)
        .filter(|pixels| (1..=MAX_PIXELS).contains(pixels));
    if width > MAX_SIDE || height > MAX_SIDE {
        return Err(Problem::TooLarge);
    }
    let pixels =
        usize::try_from(pixels.ok_or(Problem::TooLarge)?).map_err(|_| Problem::TooLarge)?;
    pixels
        .checked_mul(channels)
        .filter(|total| *total <= MAX_BUFFER)
        .ok_or(Problem::TooLarge)
}

fn allocate(size: usize) -> Result<Vec<u8>> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(size)
        .map_err(|_| Problem::TooLarge)?;
    buffer.resize(size, 0);
    Ok(buffer)
}

fn png_error(error: png::DecodingError) -> Problem {
    if matches!(error, png::DecodingError::LimitsExceeded) {
        Problem::TooLarge
    } else {
        Problem::Damaged
    }
}

fn png(bytes: &[u8]) -> Result<(DynamicImage, Orientation)> {
    let mut decoder = Decoder::new_with_limits(Cursor::new(bytes), Limits { bytes: MAX_BUFFER });
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.ignore_checksums(false);
    decoder.set_transformations(Transformations::normalize_to_color8());
    let (width, height) = decoder.read_header_info().map_err(png_error)?.size();
    raster_bytes(width, height, 4)?;
    let mut reader = decoder.read_info().map_err(png_error)?;
    if reader.info().animation_control.is_some() || reader.info().frame_control.is_some() {
        return Err(Problem::Unsupported);
    }
    let (color, depth) = reader.output_color_type();
    if depth != BitDepth::Eight || color == ColorType::Indexed {
        return Err(Problem::Unsupported);
    }
    let size = raster_bytes(width, height, color.samples())?;
    if reader.output_buffer_size() != Some(size) {
        return Err(Problem::Damaged);
    }
    let mut output = allocate(size)?;
    let meta = reader.next_frame(&mut output).map_err(png_error)?;
    if meta.width != width || meta.height != height || meta.buffer_size() != size {
        return Err(Problem::Damaged);
    }
    reader.finish().map_err(png_error)?;
    if reader.info().animation_control.is_some() || reader.info().frame_control.is_some() {
        return Err(Problem::Unsupported);
    }
    let orientation = reader
        .info()
        .exif_metadata
        .as_deref()
        .and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms);
    let image = match color {
        ColorType::Grayscale => {
            ImageBuffer::from_raw(width, height, output).map(DynamicImage::ImageLuma8)
        }
        ColorType::GrayscaleAlpha => {
            ImageBuffer::from_raw(width, height, output).map(DynamicImage::ImageLumaA8)
        }
        ColorType::Rgb => ImageBuffer::from_raw(width, height, output).map(DynamicImage::ImageRgb8),
        ColorType::Rgba => {
            ImageBuffer::from_raw(width, height, output).map(DynamicImage::ImageRgba8)
        }
        ColorType::Indexed => return Err(Problem::Unsupported),
    };
    Ok((image.ok_or(Problem::Damaged)?, orientation))
}

fn jpeg(bytes: &[u8]) -> Result<(DynamicImage, Orientation)> {
    if !bytes.ends_with(&[0xff, 0xd9]) {
        return Err(Problem::Damaged);
    }
    let options = DecoderOptions::new_safe()
        .set_strict_mode(true)
        .set_max_width(MAX_SIDE as usize)
        .set_max_height(MAX_SIDE as usize)
        .set_use_unsafe(false)
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().map_err(|error| match error {
        zune_jpeg::errors::DecodeErrors::LargeDimensions(_) => Problem::TooLarge,
        zune_jpeg::errors::DecodeErrors::Unsupported(_) => Problem::Unsupported,
        _ => Problem::Damaged,
    })?;
    let info = decoder.info().ok_or(Problem::Damaged)?;
    if !info.sof.is_sequential_dct()
        || !matches!(info.components, 1 | 3)
        || !matches!(
            info.sample_ratio,
            SampleRatios::None | SampleRatios::H | SampleRatios::V | SampleRatios::HV
        )
        || !matches!(
            decoder.input_colorspace(),
            Some(ColorSpace::Luma | ColorSpace::RGB | ColorSpace::YCbCr)
        )
    {
        return Err(Problem::Unsupported);
    }
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    let orientation = info
        .exif_data
        .as_deref()
        .and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms);
    drop(info);
    let size = raster_bytes(width, height, 3)?;
    if decoder.output_buffer_size() != Some(size) {
        return Err(Problem::Damaged);
    }
    let mut output = allocate(size)?;
    decoder
        .decode_into(&mut output)
        .map_err(|_| Problem::Damaged)?;
    let image = ImageBuffer::from_raw(width, height, output).ok_or(Problem::Damaged)?;
    Ok((DynamicImage::ImageRgb8(image), orientation))
}

pub(super) fn raster(bytes: &[u8]) -> Result<(DynamicImage, Orientation)> {
    use kilogram_runtime_ipc::account3::preview::ENCODED_LIMIT;
    if !(1..=ENCODED_LIMIT).contains(&bytes.len()) {
        return Err(Problem::TooLarge);
    }
    match image::guess_format(bytes) {
        Ok(ImageFormat::Png) => png(bytes),
        Ok(ImageFormat::Jpeg) => jpeg(bytes),
        _ => Err(Problem::Unsupported),
    }
}

pub(super) fn texture(
    mut image: DynamicImage,
    orientation: Orientation,
    renderer_side: usize,
    cancelled: &impl Fn() -> bool,
) -> Result<ColorImage> {
    if cancelled() {
        return Err(Problem::Cancelled);
    }
    let side = TEXTURE_SIDE.min(renderer_side);
    if side == 0 {
        return Err(Problem::Unavailable);
    }
    let (w, h) = image.dimensions();
    let (wf, hf) = (f64::from(w), f64::from(h));
    let scale = 1.0_f64
        .min(side as f64 / wf.max(hf))
        .min((TEXTURE_PIXELS as f64 / (wf * hf)).sqrt());
    let target = (
        (wf * scale).floor().max(1.0) as u32,
        (hf * scale).floor().max(1.0) as u32,
    );
    if target != (w, h) {
        image = image.thumbnail_exact(target.0, target.1);
    }
    if cancelled() {
        return Err(Problem::Cancelled);
    }
    image.apply_orientation(orientation);
    let size = [image.width() as usize, image.height() as usize];
    let pixels = size[0]
        .checked_mul(size[1])
        .filter(|count| *count <= TEXTURE_PIXELS)
        .ok_or(Problem::TooLarge)?;
    if size[0] > side || size[1] > side {
        return Err(Problem::TooLarge);
    }
    let mut output = Vec::new();
    output
        .try_reserve_exact(pixels)
        .map_err(|_| Problem::TooLarge)?;
    for (x, _, pixel) in image.pixels() {
        if x == 0 && cancelled() {
            return Err(Problem::Cancelled);
        }
        let [r, g, b, a] = pixel.0;
        output.push(Color32::from_rgba_unmultiplied(r, g, b, a));
    }
    Ok(ColorImage::new(size, output))
}
