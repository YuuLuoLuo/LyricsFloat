//! 封面解码（Windows WIC）：data URL → 48×48 RGBA（任务栏用）+ 主色（取色用）。

#[derive(Clone, Debug)]
pub struct CoverData {
    pub rgba48: Vec<u8>,
    pub color: String,
}

pub fn b64_decode(input: &str) -> Option<Vec<u8>> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut vals = [255u8; 128];
    for (i, &c) in TABLE.iter().enumerate() {
        vals[c as usize] = i as u8;
    }
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for b in bytes {
        if b == b'=' {
            break;
        }
        if b >= 128 {
            return None;
        }
        let v = vals[b as usize];
        if v == 255 {
            return None;
        }
        buf = (buf << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

pub fn decode_data_url(url: &str) -> Option<Vec<u8>> {
    let b64 = match url.split_once("base64,") {
        Some((_, rest)) => rest,
        None => url,
    };
    b64_decode(b64)
}

fn dominant_color(rgba: &[u8]) -> String {
    let mut r = 0.0f64;
    let mut g = 0.0f64;
    let mut b = 0.0f64;
    let mut w = 0.0f64;
    for px in rgba.chunks_exact(4) {
        let rr = px[0] as f64;
        let gg = px[1] as f64;
        let bb = px[2] as f64;
        let max = rr.max(gg).max(bb);
        let min = rr.min(gg).min(bb);
        let sat = if max == 0.0 { 0.0 } else { (max - min) / max };
        let lum = (rr * 299.0 + gg * 587.0 + bb * 114.0) / 1000.0;
        if lum < 24.0 || lum > 236.0 || sat < 0.12 {
            continue;
        }
        let weight = sat * (1.0 - (lum - 128.0).abs() / 160.0);
        r += rr * weight;
        g += gg * weight;
        b += bb * weight;
        w += weight;
    }
    if w < 0.001 {
        return "#808080".into();
    }
    let hex = |v: f64| {
        let n = (v / w).round().clamp(0.0, 255.0) as u8;
        format!("{n:02x}")
    };
    format!("#{}{}{}", hex(r), hex(g), hex(b))
}

fn lift_for_readability(color: &str) -> [u8; 3] {
    let mut rgb = parse_hex_rgb(color).unwrap_or([255, 255, 255]);
    for _ in 0..3 {
        let lum = (0.299 * rgb[0] as f64 + 0.587 * rgb[1] as f64 + 0.114 * rgb[2] as f64) / 255.0;
        if lum >= 0.62 {
            break;
        }
        for v in &mut rgb {
            *v = (*v as f64 + (255.0 - *v as f64) * 0.28).round().clamp(0.0, 255.0) as u8;
        }
    }
    rgb
}

pub fn lift_color(color: &str) -> [u8; 3] {
    lift_for_readability(color)
}

pub fn parse_hex_rgb(hex: &str) -> Option<[u8; 3]> {
    let t = hex.trim().trim_start_matches('#');
    if t.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(t, 16).ok()?;
    Some([((n >> 16) & 255) as u8, ((n >> 8) & 255) as u8, (n & 255) as u8])
}

#[cfg(windows)]
fn scale_rgba(
    factory: &windows::Win32::Graphics::Imaging::IWICImagingFactory,
    source: &windows::Win32::Graphics::Imaging::IWICBitmapSource,
    w: u32,
    h: u32,
) -> Option<Vec<u8>> {
    use windows::core::Interface;
    use windows::Win32::Graphics::Imaging::{
        WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
        GUID_WICPixelFormat32bppRGBA,
    };
    unsafe {
        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler.Initialize(source, w, h, WICBitmapInterpolationModeFant).ok()?;
        let conv = factory.CreateFormatConverter().ok()?;
        conv.Initialize(
            &scaler,
            &GUID_WICPixelFormat32bppRGBA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .ok()?;
        let src: windows::Win32::Graphics::Imaging::IWICBitmapSource = conv.cast().ok()?;
        let mut buf = vec![0u8; (w * h * 4) as usize];
        src.CopyPixels(std::ptr::null(), w * 4, &mut buf).ok()?;
        Some(buf)
    }
}

/// 从 data URL（或裸 base64）解码封面，缩放并计算主色。
#[cfg(windows)]
pub fn analyze(url: &str) -> Option<CoverData> {
    use windows::core::Interface;
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, IWICBitmapSource, WICDecodeMetadataCacheOnDemand,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    };
    let bytes = decode_data_url(url)?;
    if bytes.is_empty() {
        return None;
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: windows::Win32::Graphics::Imaging::IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = factory.CreateStream().ok()?;
        stream.InitializeFromMemory(&bytes).ok()?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let src: IWICBitmapSource = frame.cast().ok()?;
        let (mut sw, mut sh) = (0u32, 0u32);
        src.GetSize(&mut sw, &mut sh).ok()?;
        if sw == 0 || sh == 0 {
            return None;
        }
        // 居中裁成正方形：先生成 48×48，再按原图比例裁会拉伸；
        // 简单做法是缩放到正方形（任务栏封面本来就是小方块，轻微拉伸可接受）。
        let rgba48 = scale_rgba(&factory, &src, 48, 48)?;
        let rgba24 = scale_rgba(&factory, &src, 24, 24)?;
        let color = dominant_color(&rgba24);
        Some(CoverData { rgba48, color })
    }
}

#[cfg(not(windows))]
pub fn analyze(_url: &str) -> Option<CoverData> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64_roundtrip() {
        let data = b"hello world";
        let enc = "aGVsbG8gd29ybGQ=";
        assert_eq!(b64_decode(enc).unwrap(), data);
        assert_eq!(decode_data_url("data:image/png;base64,aGVsbG8gd29ybGQ=").unwrap(), data);
    }


    #[test]
    fn analyze_png_icon() {
        let bytes = include_bytes!("../icons/32x32.png");
        const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut enc = String::new();
        for chunk in bytes.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = *chunk.get(1).unwrap_or(&0) as u32;
            let b2 = *chunk.get(2).unwrap_or(&0) as u32;
            let n = (b0 << 16) | (b1 << 8) | b2;
            enc.push(TABLE[(n >> 18) as usize & 63] as char);
            enc.push(TABLE[(n >> 12) as usize & 63] as char);
            enc.push(if chunk.len() > 1 { TABLE[(n >> 6) as usize & 63] as char } else { '=' });
            enc.push(if chunk.len() > 2 { TABLE[n as usize & 63] as char } else { '=' });
        }
        let url = format!("data:image/png;base64,{enc}");
        let data = analyze(&url).expect("decode png via WIC");
        assert_eq!(data.rgba48.len(), 48 * 48 * 4);
        assert!(data.color.starts_with('#') && data.color.len() == 7);
    }

    #[test]
    fn dominant_color_fallback() {
        // 纯黑像素全部被过滤 → 中灰
        let black = vec![0u8; 24 * 24 * 4];
        assert_eq!(dominant_color(&black), "#808080");
    }
}
