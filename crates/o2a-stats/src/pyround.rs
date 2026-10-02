//! half-even 舍入（四舍六入五成双：恰好 .5 时向偶数取整）。
//! `f64::round` 是 half-away-from-zero，直接用会在 tie 场景产生偏差。
//! `format!("{:.n$}", x)` 的十进制格式化同为 half-even（已用 13/20000、0.125、
//! 0.375、1.0000005 等探针核对），格式化后 parse 回 f64。

pub fn py_round(x: f64, n: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{:.*}", n, x).parse::<f64>().unwrap_or(x)
}

/// 千位分隔。
pub fn thousands(n: i64) -> String {
    let neg = n < 0;
    let digits = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if neg {
        format!("-{out}")
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banker_ties_match_python() {
        // half-even：13/20000 → 0.0006（4 位）/ 0.125 → 0.12、0.375 → 0.38（2 位）
        assert_eq!(py_round(13.0 / 20000.0, 4), 0.0006);
        assert_eq!(py_round(0.125, 2), 0.12);
        assert_eq!(py_round(0.375, 2), 0.38);
        assert_eq!(py_round(2.5, 0), 2.0);
        assert_eq!(py_round(3.5, 0), 4.0);
        assert_eq!(py_round(5000.0 / 6000.0, 4), 0.8333);
    }

    #[test]
    fn thousands_format() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(1234567), "1,234,567");
        assert_eq!(thousands(-9876), "-9,876");
    }
}
