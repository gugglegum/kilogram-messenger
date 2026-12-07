use super::*;
use image::{
    ExtendedColorType, ImageEncoder, Rgb, RgbImage, codecs::jpeg::JpegEncoder,
    codecs::png::PngEncoder,
};

fn color(image: &ColorImage, x: usize, y: usize) -> [u8; 4] {
    image.pixels[y * image.size[0] + x].to_srgba_unmultiplied()
}

#[test]
fn image_preview_exact_pixels_orientation_and_limits() -> anyhow::Result<()> {
    let alpha = [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 0, 0, 255, 255, 0, 255];
    let mut buffer = Vec::new();
    PngEncoder::new(&mut buffer).write_image(&alpha, 2, 2, ExtendedColorType::Rgba8)?;
    let (jpeg, orientation) = raster(&buffer).expect("static alpha PNG");
    let rgba = texture(jpeg, orientation, 2048, &|| false).expect("RGBA texture");
    assert_eq!(rgba.size, [2, 2]);
    assert_eq!(color(&rgba, 0, 0), [255, 0, 0, 255]);
    assert_eq!(color(&rgba, 1, 0), [0, 255, 0, 255]);
    assert_eq!(color(&rgba, 0, 1), [0, 0, 0, 0]);
    assert_eq!(color(&rgba, 1, 1), [255, 255, 0, 255]);
    assert!(matches!(
        raster(&buffer[..buffer.len() - 12]),
        Err(Problem::Damaged)
    ));

    let mut wide = Vec::new();
    PngEncoder::new(&mut wide).write_image(&vec![0; 4097], 4097, 1, ExtendedColorType::L8)?;
    assert!(matches!(raster(&wide), Err(Problem::TooLarge)));
    let mut png = Vec::new();
    let mut codec = png::Encoder::new(&mut png, 2, 1);
    codec.set_color(png::ColorType::Indexed);
    codec.set_palette(vec![255, 0, 0, 0, 0, 255]);
    codec.set_depth(png::BitDepth::Eight);
    {
        let mut writer = codec.write_header()?;
        writer.write_image_data(&[0, 1])?;
        writer.finish()?;
    }
    let (indexed, orientation) = raster(&png).expect("palette PNG");
    let palette = texture(indexed, orientation, 2048, &|| false).expect("palette texture");
    assert_eq!(color(&palette, 0, 0), [255, 0, 0, 255]);
    assert_eq!(color(&palette, 1, 0), [0, 0, 255, 255]);

    let mut apng = Vec::new();
    let mut codec = png::Encoder::new(&mut apng, 1, 1);
    codec.set_color(png::ColorType::Rgb);
    codec.set_animated(2, 0)?;
    {
        let mut writer = codec.write_header()?;
        writer.write_image_data(&[90, 60, 30])?;
        writer.write_image_data(&[5, 95, 50])?;
        writer.finish()?;
    }
    assert!(matches!(raster(&apng), Err(Problem::Unsupported)));

    let source = RgbImage::from_fn(48, 32, |x, y| {
        Rgb(match (x < 24, y < 16) {
            (true, true) => [210, 0, 0],
            (false, true) => [0, 180, 0],
            (true, false) => [0, 0, 220],
            (false, false) => [205, 200, 0],
        })
    });
    for (tag, blue, red) in [(6u8, (8, 12), (24, 12)), (2, (36, 24), (36, 8))] {
        let mut encoded = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut encoded, 98);
        encoder.set_exif_metadata(vec![
            b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, tag, 0, 0, 0, 0, 0, 0,
            0,
        ])?;
        encoder.encode_image(&source)?;
        let (image, orientation) = raster(&encoded).expect("baseline JPEG with orientation");
        let captured = texture(image, orientation, 32, &|| false).expect("bounded JPEG texture");
        if tag == 6 {
            assert_eq!(captured.size, [21, 32]);
            assert!(
                color(&captured, 5, 6)[2].abs_diff(220) <= 12,
                "rotation: blue quarter"
            );
            assert!(color(&captured, 16, 6)[0] > 196, "rotation: red quarter");
        } else {
            let (image, orientation) = raster(&encoded).expect("baseline JPEG flipped");
            let full = texture(image, orientation, 2048, &|| false).expect("flipped JPEG texture");
            assert!(color(&full, blue.0, blue.1)[2] > 200 && color(&full, red.0, red.1)[0] > 196);
        }
        assert!(matches!(
            raster(&encoded[..encoded.len() - 2]),
            Err(Problem::Damaged)
        ));
    }
    assert!(matches!(raster(b"<svg></svg>"), Err(Problem::Unsupported)));
    println!(
        "IMAGE_DECODE_PIXELS png_alpha=true palette=true jpeg_orientation6=true jpeg_orientation2=true texture_cap=true apng_corrupt_and_oversize_refused=true"
    );
    Ok(())
}
