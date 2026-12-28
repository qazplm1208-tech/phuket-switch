//! 只解码静态 PNG/JPEG。先核对尺寸，再分配像素；绝不把路径、EXIF 或原始容器写进副本。
use super::Wallpaper;
use image::{
    DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, Limits, RgbaImage,
    codecs::{
        jpeg::JpegDecoder,
        png::{CompressionType, FilterType, PngDecoder, PngEncoder},
    },
    imageops,
};
use std::io::Cursor;

const EDGE: u32 = 8192;
const PIXELS: u64 = 16 * 1024 * 1024;
const DECODED: u64 = 64 * 1024 * 1024;
const INVALID: &str = "图片不完整或格式不符，请选择静态 PNG 或 JPEG 图片。";
const TOO_LARGE: &str =
    "图片过大，请使用单边不超过 8192 像素、总像素不超过 1677 万且解码后不超过 64 MiB 的图片。";

fn limits() -> Limits {
    let mut limit = Limits::default();
    limit.max_image_width = Some(EDGE);
    limit.max_image_height = Some(EDGE);
    limit.max_alloc = Some(DECODED);
    limit
}

fn problem(e: image::ImageError) -> String {
    if matches!(e, image::ImageError::Limits(_)) {
        TOO_LARGE
    } else {
        INVALID
    }
    .into()
}

fn render(mut decoder: impl ImageDecoder) -> Result<Wallpaper, String> {
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 {
        return Err(INVALID.into());
    }
    if w > EDGE
        || h > EDGE
        || u64::from(w) * u64::from(h) > PIXELS
        || decoder.total_bytes() > DECODED
    {
        return Err(TOO_LARGE.into());
    }
    let orientation = decoder.orientation().map_err(problem)?;
    let mut img = DynamicImage::from_decoder(decoder).map_err(problem)?;
    // 整数缩图不产生原始宽度乘目标高度的浮点中间层；旋转与 RGBA 展开均放在缩图之后。
    let bounds = if w >= h { (2048, 1280) } else { (1280, 2048) };
    if w > bounds.0 || h > bounds.1 {
        img = img.thumbnail(bounds.0, bounds.1);
    }
    img.apply_orientation(orientation);
    let sharp = img.into_rgba8();
    let (w, h) = sharp.dimensions();
    let side = w.max(h);
    let scaled = |n: u32| {
        if side <= 384 {
            n
        } else {
            ((n * 384 + side / 2) / side).max(1)
        }
    };
    let mut small = imageops::thumbnail(&sharp, scaled(w), scaled(h));
    // 在小图上预乘透明度再模糊，避免透明像素的隐藏颜色渗入玻璃边缘。
    for pixel in small.pixels_mut() {
        let a = u16::from(pixel[3]);
        if a < 255 {
            for c in &mut pixel.0[..3] {
                *c = ((u16::from(*c) * a + 127) / 255) as u8;
            }
        }
    }
    let mut blurred = imageops::fast_blur(&small, 9.0);
    for pixel in blurred.pixels_mut() {
        let a = u16::from(pixel[3]);
        if a > 0 && a < 255 {
            for c in &mut pixel.0[..3] {
                *c = ((u16::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    Ok(Wallpaper { sharp, blurred })
}

pub(super) fn decode(bytes: &[u8], format: ImageFormat) -> Result<Wallpaper, String> {
    if image::guess_format(bytes).ok() != Some(format) {
        return Err(INVALID.into());
    }
    match format {
        ImageFormat::Png if bytes.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82") => {
            let decoder = PngDecoder::with_limits(Cursor::new(bytes), limits()).map_err(problem)?;
            if decoder.is_apng().map_err(problem)? {
                return Err("暂不支持动画壁纸，请选择静态 PNG 或 JPEG 图片。".into());
            }
            render(decoder)
        }
        ImageFormat::Jpeg if bytes.ends_with(&[0xff, 0xd9]) => {
            let mut decoder = JpegDecoder::new(Cursor::new(bytes)).map_err(problem)?;
            decoder.set_limits(limits()).map_err(problem)?;
            render(decoder)
        }
        _ => Err(INVALID.into()),
    }
}

pub(super) fn encode(sharp: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    PngEncoder::new_with_quality(&mut bytes, CompressionType::Fast, FilterType::Sub)
        .write_image(
            sharp.as_raw(),
            sharp.width(),
            sharp.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|_| "无法生成本机壁纸副本。")?;
    if bytes.len() > super::files::MAX_COPY {
        return Err("壁纸副本过大，请选择更小的图片。".into());
    }
    Ok(bytes)
}
