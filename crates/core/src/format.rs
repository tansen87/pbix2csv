//! 类型 → 文本(S6).
//!
//! 目前只有日期部分能确定: `.idf` 里日期列存的是数值, 具体是"OLE 日序"还是
//! "100 纳秒刻度"要等真实样本确认, 所以两种换算都实现好、各自有测试, 
//! 等拿到带类型的 pbix 再决定接线哪一个.

use crate::dictionary::Value;
use crate::metadata::AmoType;

const SECS_PER_DAY: i64 = 86_400;
const MS_PER_DAY: i64 = SECS_PER_DAY * 1000;
/// 1899-12-30 到 1970-01-01 的天数
const OLE_TO_UNIX_DAYS: i64 = 25_569;

/// 1899-12-30 起的天数 → 公历年月日.
///
/// Howard Hinnant 的 civil_from_days, 纯整数运算, 对负数天也成立.
/// 注意它的基准是 1970-01-01, 而 1970-01-01 是 OLE 的第 25569 天, 所以先减掉.
pub fn days_to_civil(z: i64) -> (i64, u32, u32) {
    let z = z - OLE_TO_UNIX_DAYS + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 统一到"毫秒"再拆分: 进位由 `div_euclid` 处理, 不会出现 24 点或 60 秒.
fn render(total_ms: i128) -> String {
    let day = total_ms.div_euclid(MS_PER_DAY as i128) as i64;
    let rem = total_ms.rem_euclid(MS_PER_DAY as i128) as i64;
    let (y, m, d) = days_to_civil(day);

    let secs = rem / 1000;
    let ms = rem % 1000;
    let (hh, mm, ss) = (secs / 3600, (secs % 3600) / 60, secs % 60);

    if ms == 0 {
        format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
    } else {
        format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}.{ms:03}")
    }
}

/// OLE Automation 日序(1899-12-30 起的天数, 小数是当天的时刻)→ 文本.
///
/// 先换算成整数毫秒再拆, 避免 `0.127835648149` 这种浮点尾巴直接取模产生
/// `03:04:04.999` 的抖动.
pub fn ole_days_to_text(days: f64) -> String {
    render((days * MS_PER_DAY as f64).round() as i128)
}

/// 100 纳秒刻度(1899-12-30 起)→ 文本.
pub fn ticks_to_text(ticks: i64) -> String {
    render((ticks as i128).div_euclid(10_000).try_into().unwrap_or(0))
}

/// Decimal 的存储是"放大 10^4 的整数"(`1234.5678` → `12345678`).
///
/// 输出最短精确形态: 不补尾零, 所以 `12345.6700` 写成 `12345.67`, 
/// 而 `0.0001` 保留四位.
pub fn decimal_text(raw: i64) -> String {
    let neg = raw < 0;
    let abs = raw.unsigned_abs();
    let int = abs / 10_000;
    let frac = (abs % 10_000) as u32;

    let mut s = if frac == 0 {
        int.to_string()
    } else {
        let f = format!("{frac:04}");
        format!("{int}.{}", f.trim_end_matches('0'))
    };
    if neg && (int != 0 || frac != 0) {
        s.insert(0, '-');
    }
    s
}

/// 浮点转文本: 最短往返、不用科学计数法、不补尾零.
pub fn float_text(v: f64) -> String {
    if v == v.trunc() && v.abs() < 9.0e15 {
        return format!("{}", v as i64);
    }
    format!("{v}")
}

/// 按列类型把一个标量渲染成 CSV 里的文本.
///
/// 这是 S6 的出口: 所有类型最终都变成字符串, CSV 里没有类型可言.
pub fn render_value(ty: AmoType, v: Value<'_>) -> String {
    match (ty, v) {
        (AmoType::String, Value::Text(s)) => s.to_string(),
        (AmoType::Int64, Value::Int(i)) => i.to_string(),
        (AmoType::Int64, Value::Real(f)) => float_text(f),
        (AmoType::Double, Value::Real(f)) => float_text(f),
        (AmoType::Double, Value::Int(i)) => float_text(i as f64),
        (AmoType::Decimal, Value::Int(i)) => decimal_text(i),
        (AmoType::Decimal, Value::Real(f)) => decimal_text((f * 10_000.0).round() as i64),
        (AmoType::DateTime, Value::Real(f)) => ole_days_to_text(f),
        (AmoType::DateTime, Value::Int(i)) => ticks_to_text(i),
        (AmoType::Bool, Value::Int(i)) => bool_text(i != 0),
        (AmoType::Bool, Value::Real(f)) => bool_text(f != 0.0),
        // 类型和值对不上时宁可直接吐原值, 也不要丢数据
        (_, Value::Text(s)) => s.to_string(),
        (_, Value::Int(i)) => i.to_string(),
        (_, Value::Real(f)) => float_text(f),
    }
}

fn bool_text(b: bool) -> String {
    if b { "true".into() } else { "false".into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ole_days_to_text_format() {
        // 期望值由 Python 的 datetime 算出, 不是手推
        assert_eq!(ole_days_to_text(0.0), "1899-12-30 00:00:00");
        assert_eq!(ole_days_to_text(2.0), "1900-01-01 00:00:00");
        assert_eq!(ole_days_to_text(36585.0), "2000-02-29 00:00:00");
        assert_eq!(ole_days_to_text(46024.0), "2026-01-02 00:00:00");
        assert_eq!(
            ole_days_to_text(46024.127835648149),
            "2026-01-02 03:04:05"
        );
        assert_eq!(ole_days_to_text(-693593.0), "0001-01-01 00:00:00");
        assert_eq!(
            ole_days_to_text(2958465.999988426),
            "9999-12-31 23:59:59"
        );
        assert_eq!(
            ole_days_to_text(50424.134814803234),
            "2038-01-19 03:14:07.999"
        );
    }

    #[test]
    fn ticks_to_text_format() {
        assert_eq!(ticks_to_text(0), "1899-12-30 00:00:00");
        assert_eq!(ticks_to_text(1_728_000_000_000), "1900-01-01 00:00:00");
        assert_eq!(
            ticks_to_text(39_764_846_450_000_000),
            "2026-01-02 03:04:05"
        );
        assert_eq!(
            ticks_to_text(2_556_114_623_990_000_000),
            "9999-12-31 23:59:59"
        );
        assert_eq!(
            ticks_to_text(-599_264_352_000_000_000),
            "0001-01-01 00:00:00"
        );
    }

    #[test]
    fn no_overflow_past_midnight() {
        let day = 46024.0;
        let near = day + (MS_PER_DAY as f64 - 1.4) / MS_PER_DAY as f64;
        assert_eq!(ole_days_to_text(near), "2026-01-02 23:59:59.999");

        // 86399999.6 ms 进位成次日 00:00:00, 且不能出现 "24:00:00"
        let over = day + (MS_PER_DAY as f64 - 0.4) / MS_PER_DAY as f64;
        assert_eq!(ole_days_to_text(over), "2026-01-03 00:00:00");
    }

    #[test]
    fn decimal_scaled_by_four() {
        // 值来自 s6_types.pbix 的真实字典
        assert_eq!(decimal_text(12_345_678), "1234.5678");
        assert_eq!(decimal_text(-999_999), "-99.9999");
        assert_eq!(decimal_text(1), "0.0001");
        assert_eq!(decimal_text(0), "0");
        assert_eq!(decimal_text(-100), "-0.01");
        assert_eq!(decimal_text(123_456_700), "12345.67");
        assert_eq!(decimal_text(999_999_000_0), "999999");
    }

    #[test]
    fn float_without_scientific_notation() {
        assert_eq!(float_text(0.1), "0.1");
        assert_eq!(float_text(0.3333333333333333), "0.3333333333333333");
        assert_eq!(float_text(1e20), "100000000000000000000");
        assert_eq!(float_text(1e-20), "0.00000000000000000001");
        assert_eq!(float_text(-1.234e-7), "-0.0000001234");
        assert_eq!(float_text(2.0), "2");
    }

    #[test]
    fn render_value_by_type() {
        assert_eq!(render_value(AmoType::Bool, Value::Int(1)), "true");
        assert_eq!(render_value(AmoType::Bool, Value::Int(0)), "false");
        assert_eq!(render_value(AmoType::Int64, Value::Int(42)), "42");
        assert_eq!(
            render_value(AmoType::DateTime, Value::Real(46024.127835648149)),
            "2026-01-02 03:04:05"
        );
        assert_eq!(render_value(AmoType::Decimal, Value::Int(12_345_678)), "1234.5678");
        assert_eq!(render_value(AmoType::String, Value::Text("a,b")), "a,b");
        // 类型和值对不上时不要丢数据
        assert_eq!(render_value(AmoType::Double, Value::Text("x")), "x");
    }
}