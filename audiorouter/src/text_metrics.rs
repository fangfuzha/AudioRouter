//! 量文本渲染宽度（DIP），供侧栏展开宽度自适应。
//!
//! 主路径是 DirectWrite（IDWriteTextLayout::GetMetrics）：WinUI 的文字渲染
//! 就是 DirectWrite，量出来的宽度就是实际渲染宽度——GDI 与 DirectWrite 的
//! 字形度量有出入（可变字体实例、hinting），零余量下最后一个字会被切一半，
//! 换用同一引擎量之后这个问题从源头消失，不需要安全余量。

use std::collections::HashMap;
use std::sync::LazyLock;

use parking_lot::Mutex;
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_TEXT_METRICS,
};
use windows_core::HSTRING;

/// NavigationViewItem 的文字字号（DIP）。
const NAV_ITEM_FONT_SIZE: f64 = 14.0;

/// 度量含中文的文本用的字体：WinUI 中文界面默认就是雅黑。
const MEASURE_FONT_CJK: &str = "Microsoft YaHei UI";

/// 度量纯西文文本用的字体：WinUI 的西文默认字体是 Segoe UI Variable，
/// 雅黑量西文会把宽度算大。
const MEASURE_FONT_LATIN: &str = "Segoe UI Variable Text";

/// (文本, 字号) → DIP 宽度的缓存。渲染每帧都会调，但语言与字号没变时
/// 结果完全一样，缓存掉免得每帧走一遍 DirectWrite。
static WIDTH_CACHE: LazyLock<Mutex<HashMap<(String, u64), f64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// DirectWrite 工厂：懒创建。UI 线程是 STA、COM 已初始化，直接可用。
static DWRITE_FACTORY: LazyLock<Mutex<Option<IDWriteFactory>>> = LazyLock::new(|| Mutex::new(None));

/// (字体名, 字号) → TextFormat 的缓存：格式对象不可变，建一次就够。
/// (字体名, 字号) → TextFormat 的缓存：格式对象不可变，建一次就够。
type TextFormatMap = HashMap<(String, u32), Option<IDWriteTextFormat>>;
static TEXT_FORMAT_CACHE: LazyLock<Mutex<TextFormatMap>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 量一段文本在指定字号下的渲染宽度（DIP）。
///
/// 在 UI 线程调用即可：每次只量一两个字符串，成本可忽略。
/// DirectWrite 失败时退回按字符数估算的宽度，不 panic——宽度只是估算，
/// 兜底值偏宽总比偏窄好（偏窄会把文字截断）。
pub fn text_width_dip(text: &str, font_size: f64) -> f64 {
    // 字号按整数 DIP 参与缓存键：14.0 与 14.4 没必要量两遍。
    let key = (text.to_string(), font_size.round() as u64);
    {
        let cache = WIDTH_CACHE.lock();
        if let Some(width) = cache.get(&key) {
            return *width;
        }
    }
    let width = dwrite_measure(text, font_size).unwrap_or_else(|| estimate_width(text));
    WIDTH_CACHE.lock().insert(key, width);
    width
}

/// NavigationViewItem 文字（14 DIP）的渲染宽度。
pub fn nav_item_text_width(text: &str) -> f64 {
    text_width_dip(text, NAV_ITEM_FONT_SIZE)
}

/// DirectWrite 路径：与 WinUI 渲染同一引擎，宽度即实际渲染宽度。
fn dwrite_measure(text: &str, font_size: f64) -> Option<f64> {
    // 混合文本要按字形分段分别量：WinUI 里「GitHub 仓库」的拉丁字母走
    // Segoe、汉字走雅黑，整串丢给一个字体量会偏。
    let mut total = 0.0;
    for (run, face) in split_by_script(text) {
        total += dwrite_measure_run(&run, font_size, face)?;
    }
    if total <= 0.0 {
        return None;
    }
    Some(total)
}

/// 量一段同字体文本的 DirectWrite 宽度（DIP）。
fn dwrite_measure_run(text: &str, font_size: f64, face_name: &str) -> Option<f64> {
    if text.is_empty() {
        return Some(0.0);
    }
    let factory = dwrite_factory()?;
    let format = text_format(face_name, font_size)?;
    let wide: Vec<u16> = text.encode_utf16().collect();
    // 最大宽度给足，避免布局把文本折行（折行后 width 只反映第一行）。
    let metrics = unsafe {
        let layout = factory
            .CreateTextLayout(&wide, &format, 4096.0, 200.0)
            .ok()?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut metrics).ok()?;
        metrics
    };
    Some(metrics.width as f64)
}

/// 取 DirectWrite 工厂（首次调用时创建；失败返回 None，整体退回估算宽度）。
fn dwrite_factory() -> Option<IDWriteFactory> {
    let factory = {
        let mut guard = DWRITE_FACTORY.lock();
        if guard.is_none() {
            *guard =
                unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED).ok() };
        }
        guard.as_ref()?.clone()
    };
    Some(factory)
}

/// 取（或创建并缓存）某个字体、某个字号的 TextFormat。
fn text_format(face_name: &str, font_size: f64) -> Option<IDWriteTextFormat> {
    let key = (face_name.to_string(), font_size.round() as u32);
    {
        let cache = TEXT_FORMAT_CACHE.lock();
        if let Some(f) = cache.get(&key) {
            return f.clone();
        }
    }
    let factory = dwrite_factory()?;
    let family = HSTRING::from(face_name);
    let locale = HSTRING::new();
    let format = unsafe {
        factory
            .CreateTextFormat(
                &family,
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font_size as f32,
                &locale,
            )
            .ok()?
    };
    TEXT_FORMAT_CACHE.lock().insert(key, Some(format.clone()));
    Some(format)
}

/// 把文本按「汉字段 / 西文段」切分，每段配对应字体。
fn split_by_script(text: &str) -> Vec<(String, &'static str)> {
    let mut runs: Vec<(String, &'static str)> = Vec::new();
    for ch in text.chars() {
        let face = if is_cjk(ch) {
            MEASURE_FONT_CJK
        } else {
            MEASURE_FONT_LATIN
        };
        match runs.last_mut() {
            Some((run, last_face)) if *last_face == face => run.push(ch),
            _ => runs.push((ch.to_string(), face)),
        }
    }
    runs
}

/// 汉字（含常用扩展区）用雅黑度量，其余字符用 Segoe UI Variable。
fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0xF900..=0xFAFF | 0x3000..=0x303F | 0xFF00..=0xFFEF)
}

/// DirectWrite 不可用时的兜底宽度：14 DIP 字号下 ASCII 字符平均约 8 DIP 宽，
/// 至少给 60 DIP，避免空文本把侧栏算得过窄。
fn estimate_width(text: &str) -> f64 {
    (text.chars().count() as f64 * 8.0).max(60.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_width_is_sane() {
        // DIP 宽度应当与 DPI 无关：无论 100% 还是 200% 缩放，
        // 同一文本的 DIP 宽度都落在这个合理区间内。
        for text in ["设置", "Settings", "主页", "GitHub Repository", "Home"] {
            let width = nav_item_text_width(text);
            // 14 DIP 字号下，一个汉字约 14 DIP 宽，一个西文字母约 6~9 DIP。
            assert!((10.0..=400.0).contains(&width), "{text}: {width}");
        }
    }

    #[test]
    fn mixed_script_splits_by_font() {
        // 中英混排要分段：WinUI 里拉丁字母走 Segoe、汉字走雅黑，
        // 整串丢给一个字体量出来的宽度不准。
        let runs = split_by_script("GitHub 仓库");
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].0, "GitHub ");
        assert_eq!(runs[1].0, "仓库");
        assert_eq!(runs[0].1, MEASURE_FONT_LATIN);
        assert_eq!(runs[1].1, MEASURE_FONT_CJK);
    }

    #[test]
    fn cache_returns_same_value() {
        // 同一 (文本, 字号) 第二次调用必须命中缓存，值与首次一致。
        let a = nav_item_text_width("设置");
        let b = nav_item_text_width("设置");
        assert_eq!(a, b);

        // 缓存键里字号按整数 DIP 归一：14.0 与 14.4 视为同一字号。
        assert_eq!(
            text_width_dip("Settings", 14.0),
            text_width_dip("Settings", 14.4)
        );
    }
}
