//! 剪贴板图片提取与标准化：供 SSH 终端（上传到远端 `/tmp` 后粘贴路径）与 AI 对话输入框（多模态附件）共用。
//!
//! 关键细节：Windows 截图（`CF_DIB`）在 `gpui-pre` 里会以 `ImageFormat::Bmp` 返回，
//! 但模型接口与远端 CLI 普遍只认 PNG/JPEG/WebP/GIF，因此这里会把 BMP（及其他位图格式）统一转成 PNG。

use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{ClipboardEntry, ClipboardItem, ImageFormat};
use zeeterm_core::ai::agent::ImageAttachment;

use crate::i18n::{Msg, t};

/// 单张粘贴图片的最大字节数（20 MiB），与主流模型接口上限对齐并避免把大文件拖进内存。
pub const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;

/// AI 聊天输入框单条消息最多附带的图片张数。
pub const MAX_CHAT_IMAGES: usize = 5;

static PASTE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug)]
enum ClipImgMsg {
    TooLarge,
    UnsupportedFormat,
    DecodeFailed,
    ReadFailed,
}

impl Msg for ClipImgMsg {
    fn zh(&self) -> &'static str {
        match self {
            Self::TooLarge => "图片超过 20 MB 上限，未粘贴",
            Self::UnsupportedFormat => "不支持该剪贴板图片格式",
            Self::DecodeFailed => "无法解析剪贴板中的图片",
            Self::ReadFailed => "无法读取剪贴板中的图片文件",
        }
    }

    fn en(&self) -> &'static str {
        match self {
            Self::TooLarge => "Image exceeds the 20 MB limit and was not pasted",
            Self::UnsupportedFormat => "Unsupported clipboard image format",
            Self::DecodeFailed => "Could not decode clipboard image",
            Self::ReadFailed => "Could not read image file from clipboard",
        }
    }
}

/// 标准化后的粘贴图片（可直接传给模型或经 SFTP 写入远端）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PastedImage {
    pub mime: String,
    pub ext: &'static str,
    pub bytes: Vec<u8>,
    pub name: Option<String>,
}

impl PastedImage {
    pub fn to_attachment(&self) -> ImageAttachment {
        ImageAttachment {
            mime: self.mime.clone(),
            data: self.bytes.clone(),
        }
    }

    pub fn display_label(&self, one_based_index: usize) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| format!("image-{one_based_index}.{}", self.ext))
    }
}

/// 从剪贴板项里解析出的有效载荷。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardPayload {
    Text(String),
    Images(Vec<PastedImage>),
    Error(String),
    Empty,
}

/// AI 对话输入框的剪贴板检查结果：界面线程上不做文件 I/O，只先按剩余名额截断。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardInspect {
    Text(String),
    /// 剪贴板里直接带的位图图片（已按 `max_images` 截断，`overflow` 为因超限未处理的张数）。
    Images {
        images: Vec<PastedImage>,
        overflow: usize,
    },
    /// 剪贴板里复制的外部图片文件路径（未读盘，交由后台线程调用 [`load_image_paths`] 读取）。
    ImagePaths {
        paths: Vec<std::path::PathBuf>,
        overflow: usize,
    },
    Error(String),
    Empty,
}

/// 检查剪贴板内容以供 AI 对话输入框粘贴：
/// - 优先文本（保持普通文字粘贴行为不变）；
/// - 位图图片按 `max_images` 先截断再解码，避免超限图片白做 BMP 转码；
/// - 外部文件路径只检查扩展名并按 `max_images` 截断，**不在界面线程读盘**，由调用方放到后台调用 [`load_image_paths`]。
pub fn inspect_clipboard_for_chat(item: &ClipboardItem, max_images: usize) -> ClipboardInspect {
    for entry in item.entries() {
        if let ClipboardEntry::String(string) = entry
            && !string.text().is_empty()
        {
            return ClipboardInspect::Text(string.text().to_owned());
        }
    }

    let mut total_bitmaps = 0usize;
    let mut images = Vec::new();
    let mut last_error: Option<String> = None;
    for entry in item.entries() {
        if let ClipboardEntry::Image(img) = entry {
            if img.bytes().is_empty() {
                continue;
            }
            total_bitmaps += 1;
            if images.len() >= max_images {
                continue;
            }
            match normalize_gpui_image(img.format(), img.bytes()) {
                Ok(Some(pasted)) => images.push(pasted),
                Ok(None) => {}
                Err(err) => last_error = Some(err),
            }
        }
    }
    if total_bitmaps > 0 {
        let overflow = total_bitmaps.saturating_sub(max_images);
        if !images.is_empty() || max_images == 0 {
            return ClipboardInspect::Images { images, overflow };
        }
        if let Some(err) = last_error {
            return ClipboardInspect::Error(err);
        }
    }

    for entry in item.entries() {
        if let ClipboardEntry::ExternalPaths(ext) = entry {
            let paths = ext.paths();
            if !paths.is_empty() && paths.iter().all(|path| image_ext_kind(path).is_some()) {
                let take_n = paths.len().min(max_images);
                let overflow = paths.len().saturating_sub(max_images);
                return ClipboardInspect::ImagePaths {
                    paths: paths[..take_n].to_vec(),
                    overflow,
                };
            }
        }
    }

    if let Some(text) = item.text()
        && !text.is_empty()
    {
        return ClipboardInspect::Text(text);
    }

    ClipboardInspect::Empty
}

/// 在后台线程读取一组已截断的图片文件路径。
pub fn load_image_paths(paths: &[std::path::PathBuf]) -> Result<Vec<PastedImage>, String> {
    let mut file_images = Vec::with_capacity(paths.len());
    for path in paths {
        if !path.is_file() {
            return Err(t(ClipImgMsg::ReadFailed).to_owned());
        }
        file_images.push(load_image_file(path)?);
    }
    Ok(file_images)
}

/// 解析剪贴板内容：
/// 1. 优先文本（`ClipboardEntry::String`），保持普通文字粘贴行为不变；
/// 2. 否则看位图图片（`ClipboardEntry::Image`，Windows 截图的 BMP 自动转 PNG）；
/// 3. 否则看外部文件路径（`ClipboardEntry::ExternalPaths`）：若全部是已存在的常见图片文件则按图片读入，
///    否则退回 GPUI 默认的 `item.text()` 路径文本粘贴。
pub fn extract_clipboard(item: &ClipboardItem) -> ClipboardPayload {
    for entry in item.entries() {
        if let ClipboardEntry::String(string) = entry
            && !string.text().is_empty()
        {
            return ClipboardPayload::Text(string.text().to_owned());
        }
    }

    let mut images = Vec::new();
    let mut last_error: Option<String> = None;
    for entry in item.entries() {
        if let ClipboardEntry::Image(img) = entry {
            match normalize_gpui_image(img.format(), img.bytes()) {
                Ok(Some(pasted)) => images.push(pasted),
                Ok(None) => {}
                Err(err) => last_error = Some(err),
            }
        }
    }
    if !images.is_empty() {
        return ClipboardPayload::Images(images);
    }
    if let Some(err) = last_error {
        return ClipboardPayload::Error(err);
    }

    for entry in item.entries() {
        if let ClipboardEntry::ExternalPaths(ext) = entry {
            let paths = ext.paths();
            if !paths.is_empty() && paths.iter().all(|path| is_existing_image_file(path)) {
                let mut file_images = Vec::with_capacity(paths.len());
                for path in paths {
                    match load_image_file(path) {
                        Ok(pasted) => file_images.push(pasted),
                        Err(err) => return ClipboardPayload::Error(err),
                    }
                }
                if !file_images.is_empty() {
                    return ClipboardPayload::Images(file_images);
                }
            }
        }
    }

    if let Some(text) = item.text()
        && !text.is_empty()
    {
        return ClipboardPayload::Text(text);
    }

    ClipboardPayload::Empty
}

/// 生成远端 `/tmp` 下的唯一图片路径（只含安全 ASCII 字符，无需引号转义）。
pub fn remote_paste_path(ext: &str) -> String {
    let safe_ext = match ext {
        "png" | "jpg" | "webp" | "gif" => ext,
        _ => "png",
    };
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let seq = PASTE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid_part = std::process::id() & 0xffff;
    format!("/tmp/zeeterm-paste-{secs}-{pid_part:04x}{seq:04x}.{safe_ext}")
}

/// 把图片字节数格式化成紧凑的可读大小（如 `42 KB`、`1.3 MB`）。
pub fn format_image_size(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{} KB", (bytes + 512) / 1024)
    } else {
        format!("{bytes} B")
    }
}

fn normalize_gpui_image(format: ImageFormat, bytes: &[u8]) -> Result<Option<PastedImage>, String> {
    if bytes.is_empty() {
        return Ok(None);
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(t(ClipImgMsg::TooLarge).to_owned());
    }
    match format {
        ImageFormat::Png => Ok(Some(PastedImage {
            mime: "image/png".to_owned(),
            ext: "png",
            bytes: bytes.to_vec(),
            name: None,
        })),
        ImageFormat::Jpeg => Ok(Some(PastedImage {
            mime: "image/jpeg".to_owned(),
            ext: "jpg",
            bytes: bytes.to_vec(),
            name: None,
        })),
        ImageFormat::Webp => Ok(Some(PastedImage {
            mime: "image/webp".to_owned(),
            ext: "webp",
            bytes: bytes.to_vec(),
            name: None,
        })),
        ImageFormat::Gif => Ok(Some(PastedImage {
            mime: "image/gif".to_owned(),
            ext: "gif",
            bytes: bytes.to_vec(),
            name: None,
        })),
        ImageFormat::Bmp => {
            let png = transcode_bmp_to_png(bytes)?;
            Ok(Some(PastedImage {
                mime: "image/png".to_owned(),
                ext: "png",
                bytes: png,
                name: None,
            }))
        }
        _ => Err(t(ClipImgMsg::UnsupportedFormat).to_owned()),
    }
}

fn transcode_bmp_to_png(bmp_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let decoded = image::load_from_memory_with_format(bmp_bytes, image::ImageFormat::Bmp)
        .map_err(|_| t(ClipImgMsg::DecodeFailed).to_owned())?;
    let mut png = Vec::new();
    decoded
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|_| t(ClipImgMsg::DecodeFailed).to_owned())?;
    if png.len() > MAX_IMAGE_BYTES {
        return Err(t(ClipImgMsg::TooLarge).to_owned());
    }
    Ok(png)
}

fn image_ext_kind(path: &Path) -> Option<(&'static str, &'static str, bool)> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some(("image/png", "png", false)),
        "jpg" | "jpeg" => Some(("image/jpeg", "jpg", false)),
        "webp" => Some(("image/webp", "webp", false)),
        "gif" => Some(("image/gif", "gif", false)),
        "bmp" => Some(("image/png", "png", true)),
        _ => None,
    }
}

fn is_existing_image_file(path: &Path) -> bool {
    image_ext_kind(path).is_some() && path.is_file()
}

fn load_image_file(path: &Path) -> Result<PastedImage, String> {
    let (mime, ext, is_bmp) =
        image_ext_kind(path).ok_or_else(|| t(ClipImgMsg::UnsupportedFormat).to_owned())?;
    let meta = std::fs::metadata(path).map_err(|_| t(ClipImgMsg::ReadFailed).to_owned())?;
    if meta.len() == 0 {
        return Err(t(ClipImgMsg::DecodeFailed).to_owned());
    }
    if meta.len() as usize > MAX_IMAGE_BYTES {
        return Err(t(ClipImgMsg::TooLarge).to_owned());
    }
    let raw = std::fs::read(path).map_err(|_| t(ClipImgMsg::ReadFailed).to_owned())?;
    let bytes = if is_bmp {
        transcode_bmp_to_png(&raw)?
    } else {
        raw
    };
    let name = path.file_name().and_then(|n| n.to_str()).map(|s| {
        if is_bmp {
            let stem = path
                .file_stem()
                .and_then(|st| st.to_str())
                .unwrap_or("image");
            format!("{stem}.png")
        } else {
            s.to_owned()
        }
    });
    Ok(PastedImage {
        mime: mime.to_owned(),
        ext,
        bytes,
        name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{ClipboardString, ExternalPaths, Image};
    use std::path::PathBuf;

    fn sample_png_bytes() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .expect("encode png");
        out
    }

    fn sample_bmp_bytes() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([0, 128, 255, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Bmp)
            .expect("encode bmp");
        out
    }

    #[test]
    fn text_takes_priority_over_image_in_same_clipboard_item() {
        let item = ClipboardItem {
            entries: vec![
                ClipboardEntry::Image(Image::from_bytes(ImageFormat::Png, sample_png_bytes())),
                ClipboardEntry::String(ClipboardString::new("hello world".to_owned())),
            ],
        };
        assert_eq!(
            extract_clipboard(&item),
            ClipboardPayload::Text("hello world".to_owned())
        );
    }

    #[test]
    fn png_clipboard_image_passes_through() {
        let png = sample_png_bytes();
        let item = ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Png, png.clone()));
        match extract_clipboard(&item) {
            ClipboardPayload::Images(images) => {
                assert_eq!(images.len(), 1);
                assert_eq!(images[0].mime, "image/png");
                assert_eq!(images[0].ext, "png");
                assert_eq!(images[0].bytes, png);
            }
            other => panic!("expected Images, got {other:?}"),
        }
    }

    #[test]
    fn bmp_clipboard_image_is_converted_to_valid_png() {
        let bmp = sample_bmp_bytes();
        let item = ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Bmp, bmp));
        match extract_clipboard(&item) {
            ClipboardPayload::Images(images) => {
                assert_eq!(images.len(), 1);
                assert_eq!(images[0].mime, "image/png");
                assert_eq!(images[0].ext, "png");
                assert!(
                    images[0].bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                    "transcoded output must be PNG"
                );
            }
            other => panic!("expected transcoded PNG Images, got {other:?}"),
        }
    }

    #[test]
    fn oversized_clipboard_image_returns_error() {
        let huge = vec![0u8; MAX_IMAGE_BYTES + 1];
        let item = ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Png, huge));
        assert!(matches!(
            extract_clipboard(&item),
            ClipboardPayload::Error(_)
        ));
    }

    #[test]
    fn external_image_file_paths_are_loaded_as_images() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("shot.png");
        let png = sample_png_bytes();
        std::fs::write(&file, &png).expect("write png");

        let item = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
                vec![file].into(),
            ))],
        };
        match extract_clipboard(&item) {
            ClipboardPayload::Images(images) => {
                assert_eq!(images.len(), 1);
                assert_eq!(images[0].mime, "image/png");
                assert_eq!(images[0].name.as_deref(), Some("shot.png"));
                assert_eq!(images[0].bytes, png);
            }
            other => panic!("expected Images, got {other:?}"),
        }
    }

    #[test]
    fn external_non_image_file_paths_fall_back_to_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("notes.txt");
        std::fs::write(&file, "abc").expect("write txt");

        let item = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
                vec![PathBuf::from(&file)].into(),
            ))],
        };
        assert!(matches!(
            extract_clipboard(&item),
            ClipboardPayload::Text(_)
        ));
    }

    #[test]
    fn remote_paste_paths_are_unique_and_safe() {
        let a = remote_paste_path("png");
        let b = remote_paste_path("jpg");
        assert_ne!(a, b);
        assert!(a.starts_with("/tmp/zeeterm-paste-") && a.ends_with(".png"));
        assert!(b.starts_with("/tmp/zeeterm-paste-") && b.ends_with(".jpg"));
        assert!(!a.contains(' '));
        assert!(remote_paste_path("../evil").ends_with(".png"));
    }

    #[test]
    fn inspect_clipboard_for_chat_caps_paths_and_bitmaps_without_reading_disk() {
        let png = sample_png_bytes();
        let bitmap_item = ClipboardItem {
            entries: (0..4)
                .map(|_| ClipboardEntry::Image(Image::from_bytes(ImageFormat::Png, png.clone())))
                .collect(),
        };
        match inspect_clipboard_for_chat(&bitmap_item, 1) {
            ClipboardInspect::Images { images, overflow } => {
                assert_eq!(images.len(), 1);
                assert_eq!(overflow, 3);
            }
            other => panic!("expected capped Images, got {other:?}"),
        }

        // 不存在的文件路径：inspect 阶段不读盘，只按扩展名和上限截断。
        let paths: Vec<PathBuf> = (0..10)
            .map(|i| PathBuf::from(format!("nonexistent-shot-{i}.png")))
            .collect();
        let path_item = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(paths.into()))],
        };
        match inspect_clipboard_for_chat(&path_item, 1) {
            ClipboardInspect::ImagePaths { paths, overflow } => {
                assert_eq!(paths.len(), 1);
                assert_eq!(paths[0], PathBuf::from("nonexistent-shot-0.png"));
                assert_eq!(overflow, 9);
            }
            other => panic!("expected capped ImagePaths, got {other:?}"),
        }
    }
}
