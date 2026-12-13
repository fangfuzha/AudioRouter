//! 日志时间戳与输出格式。
//!
//! env_logger 内置的 humantime 时间戳固定输出 UTC，`format_timestamp_*`
//! 只能切精度、切不了时区，所以本地时间必须自己格式化。
//!
//! 时间取本机时区：Windows 下由 `SystemTimeToTzSpecificLocalTime` 换算
//! （`time` crate 的 `local-offset` 特性走的就是这条路径），夏令时自动生效。
//! 输出格式与 env_logger 默认格式保持一致（方括号包住头部、级别左对齐 5 字符、
//! 多行消息续行缩进 4 空格），只有时间戳的时区部分从 `Z` 变成实际偏移。

use std::io::Write;

use env_logger::fmt::Formatter;
use log::Record;
use time::OffsetDateTime;

/// 当前本地时间戳，形如 `2026-12-11T12:30:49.447605+08:00`。
///
/// 取不到系统时区时退回 UTC，绝不因为时区查询失败而丢日志。
pub fn local_timestamp() -> String {
    let now = OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc());
    let total_minutes = now.offset().whole_minutes();
    let (sign, abs_minutes) = if total_minutes < 0 {
        ('-', total_minutes.unsigned_abs())
    } else {
        ('+', total_minutes as u16)
    };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}{sign}{:02}:{:02}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        now.microsecond(),
        abs_minutes / 60,
        abs_minutes % 60,
    )
}

/// env_logger 的输出格式：`[时间戳 级别 模块路径] 消息`。
///
/// 只打印模块路径、不打印 target：没有显式指定 target 的日志调用里两者相等，
/// 都打印会把同一串路径打两遍。
pub fn format(buf: &mut Formatter, record: &Record<'_>) -> std::io::Result<()> {
    let level = record.level();
    let level_style = buf.default_level_style(level);
    // 颜色不可用时（写文件、重定向）env_logger 会给出空样式，这时也不要写 ANSI 码。
    let subtle = if level_style.is_plain() {
        None
    } else {
        Some(env_logger::fmt::style::AnsiColor::BrightBlack.on_default())
    };
    match subtle {
        Some(style) => write!(buf, "{style}[{style:#}")?,
        None => write!(buf, "[")?,
    }
    write!(buf, "{} ", local_timestamp())?;
    write!(buf, "{level_style}{level:<5}{level_style:#}")?;
    if let Some(module_path) = record.module_path() {
        write!(buf, " {module_path}")?;
    }
    match subtle {
        Some(style) => write!(buf, "{style}]{style:#} ")?,
        None => write!(buf, "] ")?,
    }
    write_args(buf, record.args())
}

/// 写消息体：换行后的续行缩进 4 空格（与 env_logger 默认行为一致）。
fn write_args(buf: &mut Formatter, args: &std::fmt::Arguments<'_>) -> std::io::Result<()> {
    let text = args.to_string();
    let mut first = true;
    for line in text.split('\n') {
        if first {
            first = false;
        } else {
            write!(buf, "\n    ")?;
        }
        write!(buf, "{line}")?;
    }
    writeln!(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_has_local_offset_shape() {
        let ts = local_timestamp();
        // 形如 2026-12-11T12:30:49.447605+08:00
        assert!(!ts.ends_with('Z'), "本地时间戳不应是 UTC 的 Z 结尾");
        assert_eq!(ts.len(), 32, "意外的戳格式: {ts}");
        assert_eq!(&ts[10..11], "T");
        assert_eq!(&ts[19..20], ".");
        assert!(
            &ts[26..27] == "+" || &ts[26..27] == "-",
            "缺少时区偏移: {ts}"
        );
    }
}
