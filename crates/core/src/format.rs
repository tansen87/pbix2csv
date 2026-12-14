//! 类型 → 文本（S6）。
//!
//! 目前只有日期部分能确定：`.idf` 里日期列存的是数值，具体是"OLE 日序"还是
//! "100 纳秒刻度"要等真实样本确认，所以两种换算都实现好、各自有测试，
//! 等拿到带类型的 pbix 再决定接线哪一个。

const SECS_PER_DAY: i64 = 86_400;
const TICKS_PER_SEC: i64 = 10_000_000;
const TICKS_PER_DAY: i64 = SECS_PER_DAY * TICKS_PER_SEC;
const MS_PER_DAY: i64 = SECS_PER_DAY * 1000;
/// 1899-12-30 到 1970-01-01 的天数
const OLE_TO_UNIX_DAYS: i64 = 25_569;

/// 1899-12-30 起的天数 → 公历年月日。
///
/// Howard Hinnant 的 civil_from_days，纯整数运算，对负数天也成立。
/// 注意它的基准是 1970-01-01, 而 1970-01-01 是 OLE 的第 25569 天, 所以先减掉。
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

/// 统一到"毫秒"再拆分：进位由 `div_euclid` 处理，不会出现 24 点或 60 秒。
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

/// OLE Automation 日序（1899-12-30 起的天数，小数是当天的时刻）→ 文本。
///
/// 先换算成整数毫秒再拆，避免 `0.127835648149` 这种浮点尾巴直接取模产生
/// `03:04:04.999` 的抖动。
pub fn ole_days_to_text(days: f64) -> String {
    render((days * MS_PER_DAY as f64).round() as i128)
}

/// 100 纳秒刻度（1899-12-30 起）→ 文本。
pub fn ticks_to_text(ticks: i64) -> String {
    render((ticks as i128).div_euclid(10_000).try_into().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 日序换算() {
        // 期望值由 Python 的 datetime 算出，不是手推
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
    fn 刻度换算() {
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
    fn 跨零点不越界() {
        // 只保留到毫秒: 86399998.6 ms 四舍五入到 23:59:59.999
        let day = 46024.0;
        let near = day + (MS_PER_DAY as f64 - 1.4) / MS_PER_DAY as f64;
        assert_eq!(ole_days_to_text(near), "2026-01-02 23:59:59.999");

        // 86399999.6 ms 进位成次日 00:00:00，且不能出现 "24:00:00"
        let over = day + (MS_PER_DAY as f64 - 0.4) / MS_PER_DAY as f64;
        assert_eq!(ole_days_to_text(over), "2026-01-03 00:00:00");
    }
}