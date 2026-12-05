//! 输出速度（token/s）口径：写入侧与读侧共用的唯一规则。
//!
//! 口径：`output_tokens / 生成秒数`，其中生成秒数优先取
//! `(duration_ms - first_token_ms) / 1000`（流式：首 chunk → 结束），
//! 不可信或不可测时退回 `duration_ms / 1000`（整请求耗时，非流式请求本来就走这条）。
//!
//! 为什么要给生成窗口设下限：`duration_ms - first_token_ms` 只有在"边生成边下发"时
//! 才等于真实生成窗口。部分上游网关会把整条 SSE 攒到最后一并送达，此时两个时间戳的
//! 差会塌缩到毫秒级（实测 0.47ms / 1.18ms），再叠加两个字段各自 2 位小数的落盘舍入，
//! 该窗口已不携带任何节奏信息，算出来是 20 万 tok/s 这类假值。低于
//! [`MIN_GEN_WINDOW_MS`] 时按整请求耗时口径——它一定可测，给出的是保守的有效吞吐。

/// 可信生成窗口下限（毫秒）。低于此值不认为构成可测量的生成窗口。
pub const MIN_GEN_WINDOW_MS: f64 = 50.0;

/// 速度分母（秒）：按口径给出"生成秒数"，无法测量时返回 0.0。
pub fn speed_seconds(duration_ms: f64, first_token_ms: Option<f64>) -> f64 {
    if let Some(first) = first_token_ms {
        let gen_ms = duration_ms - first;
        if first > 0.0 && gen_ms >= MIN_GEN_WINDOW_MS {
            return gen_ms / 1000.0;
        }
    }
    if duration_ms > 0.0 {
        duration_ms / 1000.0
    } else {
        0.0
    }
}

/// 输出速度 = `output_tokens / speed_seconds`；无输出或分母不可测时为 `None`
/// （`None` 表示"该请求不产生速度字段"，而不是 0）。
pub fn output_tokens_per_sec(
    duration_ms: f64,
    first_token_ms: Option<f64>,
    output_tokens: i64,
) -> Option<f64> {
    if output_tokens <= 0 {
        return None;
    }
    let seconds = speed_seconds(duration_ms, first_token_ms);
    (seconds > 0.0).then(|| output_tokens as f64 / seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 正常流式：窗口 = 2500-1000 = 1.5s，1000/1.5 = 666.666..
    #[test]
    fn streaming_uses_generation_window() {
        let sec = speed_seconds(2500.0, Some(1000.0));
        assert!((sec - 1.5).abs() < 1e-9, "sec={sec}");
        let rate = output_tokens_per_sec(2500.0, Some(1000.0), 1000).unwrap();
        assert!((rate - 666.6666666666666).abs() < 1e-6, "rate={rate}");
    }

    /// 窗口塌缩（上游把整条流攒到最后一并送达）：退回整请求耗时，
    /// 不再产出 199064.82 那种假值。真实记录：out=94 dur=2084.4 first=2083.93。
    #[test]
    fn collapsed_window_falls_back_to_total() {
        let sec = speed_seconds(2084.4, Some(2083.93));
        assert!((sec - 2.0844).abs() < 1e-9, "sec={sec}");
        let rate = output_tokens_per_sec(2084.4, Some(2083.93), 94).unwrap();
        assert!(rate < 100.0, "rate={rate} 应回退为整请求耗时口径");
        assert!((rate - 45.09691038188448).abs() < 1e-6, "rate={rate}");
    }

    /// 非流式 / 无首字：整请求耗时口径。
    #[test]
    fn no_first_token_uses_total() {
        let sec = speed_seconds(2000.0, None);
        assert!((sec - 2.0).abs() < 1e-9, "sec={sec}");
        let rate = output_tokens_per_sec(2000.0, None, 100).unwrap();
        assert!((rate - 50.0).abs() < 1e-9, "rate={rate}");
    }

    /// 边界：窗口恰好等于下限 → 用生成窗口；略低于下限 → 回退。
    #[test]
    fn min_window_boundary() {
        let sec = speed_seconds(1050.0, Some(1000.0));
        assert!((sec - 0.05).abs() < 1e-9, "临界应使用生成窗口 sec={sec}");
        let rate = output_tokens_per_sec(1050.0, Some(1000.0), 10).unwrap();
        assert!((rate - 200.0).abs() < 1e-9, "rate={rate}");

        let sec2 = speed_seconds(1049.9, Some(1000.0));
        assert!((sec2 - 1.0499).abs() < 1e-9, "低于下限应回退 sec={sec2}");
    }

    /// first_token_ms = 0（首 chunk 与请求同时）等价于总耗时口径。
    #[test]
    fn zero_first_token_is_total() {
        let sec = speed_seconds(2000.0, Some(0.0));
        assert!((sec - 2.0).abs() < 1e-9, "sec={sec}");
    }

    /// 无输出 → None（不写速度字段），而不是 0。
    #[test]
    fn no_output_is_none() {
        assert_eq!(output_tokens_per_sec(2000.0, Some(1000.0), 0), None);
        assert_eq!(output_tokens_per_sec(2000.0, Some(1000.0), -1), None);
    }

    /// 分母不可测（耗时缺失/为 0）→ None，避免除零放大。
    #[test]
    fn unmeasurable_denominator_is_none() {
        assert_eq!(output_tokens_per_sec(0.0, None, 10), None);
        assert_eq!(output_tokens_per_sec(0.0, Some(0.0), 10), None);
        // 首字晚于结束（时钟异常）→ 回退整请求耗时，仍给出有限值
        let rate = output_tokens_per_sec(100.0, Some(200.0), 10).unwrap();
        assert!((rate - 100.0).abs() < 1e-9, "rate={rate}");
    }
}
