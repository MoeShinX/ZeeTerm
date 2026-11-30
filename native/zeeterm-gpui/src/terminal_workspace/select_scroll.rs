//! 终端左键拖选到文字区上下边缘外时的自动滚动纯计算（U63 / issue #23）。
//!
//! 和主机树的 `main_window/drag_scroll.rs` 同思路：gpui 在指针停着不动时不会持续发移动事件，
//! 所以靠 `window.on_next_frame` 每帧按当前指针位置和经过时间算出这一帧要滚的整行数；
//! 条件不满足时停掉帧循环，不常驻。
//!
//! 终端的文字区内部不设感应带（第一行和最后一行必须能正常选中而不误滚），只有指针越过
//! `[text_top, text_bottom]` 才滚；窗格四周 8px 内边距在文字区外，窗口最大化贴边时也能触发。

use std::time::Instant;

/// 刚越过文字区上下沿时的起步速度（行 / 秒）。
pub const MIN_LINES_PER_SEC: f32 = 8.0;
/// 超出距离达到 [`RAMP_CELLS`] 个格高时的上限速度（行 / 秒）。
pub const MAX_LINES_PER_SEC: f32 = 60.0;
/// 从起步速度线性加速到上限速度所需的超出距离（以格高计）。
pub const RAMP_CELLS: f32 = 5.0;
/// 单帧最多折算的时间（秒），防止主线程卡顿后猛冲。
pub const MAX_FRAME_SECS: f32 = 0.05;

/// 按指针纵向坐标与文字区上下沿算出滚动速度（行 / 秒）：
/// - 正数：往上滚（看历史，`display_offset` 增大）；
/// - 负数：往下滚（回底部，`display_offset` 减小）；
/// - `0.0`：指针在文字区 `[text_top, text_bottom]` 内（含边界）或输入无效，不滚。
pub fn edge_speed(pointer_y: f32, text_top: f32, text_bottom: f32, cell_height: f32) -> f32 {
    if !pointer_y.is_finite()
        || !text_top.is_finite()
        || !text_bottom.is_finite()
        || !cell_height.is_finite()
        || text_bottom <= text_top
    {
        return 0.0;
    }
    let (sign, overflow) = if pointer_y < text_top {
        (1.0_f32, text_top - pointer_y)
    } else if pointer_y > text_bottom {
        (-1.0_f32, pointer_y - text_bottom)
    } else {
        return 0.0;
    };
    let ramp = cell_height.max(1.0) * RAMP_CELLS;
    let ratio = (overflow / ramp).clamp(0.0, 1.0);
    sign * (MIN_LINES_PER_SEC + (MAX_LINES_PER_SEC - MIN_LINES_PER_SEC) * ratio)
}

/// 按经过的时间（秒）折算本帧的浮点滚动行数，单帧最多折算 [`MAX_FRAME_SECS`] 秒。
pub fn scaled_lines(lines_per_sec: f32, dt_secs: f32) -> f32 {
    if !lines_per_sec.is_finite() || !dt_secs.is_finite() || dt_secs <= 0.0 {
        return 0.0;
    }
    lines_per_sec * dt_secs.min(MAX_FRAME_SECS)
}

/// 把本帧浮点滚动行数加进自动滚动专用的余数，取出整行数；方向反转时先清掉旧余数。
pub fn take_whole_lines(remainder: &mut f32, lines: f32) -> i32 {
    if !lines.is_finite() {
        return 0;
    }
    if remainder.signum() * lines.signum() < 0.0 {
        *remainder = 0.0;
    }
    let total = *remainder + lines;
    let whole = total.trunc();
    *remainder = total - whole;
    whole as i32
}

/// 在当前回滚位置下，按 `speed` 的方向是否还滚得动。
///
/// 备用屏没有回滚缓冲（`history_size == 0`、`display_offset == 0`），自然返回 `false`。
pub fn can_scroll(speed: f32, display_offset: usize, history_size: usize) -> bool {
    if speed > 0.0 {
        display_offset < history_size
    } else if speed < 0.0 {
        display_offset > 0
    } else {
        false
    }
}

/// 四种停止条件汇总：不在拖选、指针回到文字区、往上滚已到回滚顶部、往下滚已到实时底部。
pub fn should_stop(
    selecting: bool,
    pointer_y: f32,
    text_top: f32,
    text_bottom: f32,
    cell_height: f32,
    display_offset: usize,
    history_size: usize,
) -> bool {
    if !selecting {
        return true;
    }
    let speed = edge_speed(pointer_y, text_top, text_bottom, cell_height);
    !can_scroll(speed, display_offset, history_size)
}

/// 这一帧自动滚动的决策。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tick {
    /// 满足停止条件：本帧不滚，也不再挂下一帧。
    Stop,
    /// 本帧滚 `lines` 行（正 = 看历史，负 = 回底部，0 = 小数累计中）；`more` 为 `true` 时再挂下一帧。
    Scroll { lines: i32, more: bool },
}

/// 拖选自动滚动的运行态（独立于滚轮的 `wheel_remainder`）。
#[derive(Debug)]
pub struct SelectScroll {
    active: bool,
    last_tick: Instant,
    remainder: f32,
}

impl Default for SelectScroll {
    fn default() -> Self {
        Self {
            active: false,
            last_tick: Instant::now(),
            remainder: 0.0,
        }
    }
}

impl SelectScroll {
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// 启动帧循环（首次越出文字区边缘时调用）。
    pub fn start(&mut self, now: Instant) {
        self.active = true;
        self.last_tick = now;
        self.remainder = 0.0;
    }

    /// 立即停止帧循环并清掉未满一行的余数。
    pub fn stop(&mut self) {
        self.active = false;
        self.remainder = 0.0;
    }

    /// 取距离上一帧经过的秒数，并推进时间戳。
    pub fn advance_dt(&mut self, now: Instant) -> f32 {
        let dt = now.saturating_duration_since(self.last_tick).as_secs_f32();
        self.last_tick = now;
        dt
    }

    /// 结合当前状态与时间步长计算这一帧应滚动的整行数与是否继续。
    #[allow(clippy::too_many_arguments)]
    pub fn plan_tick(
        &mut self,
        selecting: bool,
        pointer_y: f32,
        text_top: f32,
        text_bottom: f32,
        cell_height: f32,
        display_offset: usize,
        history_size: usize,
        dt_secs: f32,
    ) -> Tick {
        if should_stop(
            selecting,
            pointer_y,
            text_top,
            text_bottom,
            cell_height,
            display_offset,
            history_size,
        ) {
            self.remainder = 0.0;
            return Tick::Stop;
        }
        let speed = edge_speed(pointer_y, text_top, text_bottom, cell_height);
        let raw = take_whole_lines(&mut self.remainder, scaled_lines(speed, dt_secs));
        let (lines, next_offset) = if raw > 0 {
            let room = history_size.saturating_sub(display_offset);
            let step = (raw as usize).min(room);
            (step as i32, display_offset + step)
        } else if raw < 0 {
            let step = (raw.unsigned_abs() as usize).min(display_offset);
            (-(step as i32), display_offset - step)
        } else {
            (0, display_offset)
        };
        let more = can_scroll(speed, next_offset, history_size);
        if !more {
            self.remainder = 0.0;
        }
        Tick::Scroll { lines, more }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_FRAME_SECS, MAX_LINES_PER_SEC, MIN_LINES_PER_SEC, RAMP_CELLS, SelectScroll, Tick,
        edge_speed, scaled_lines, should_stop, take_whole_lines,
    };

    const TOP: f32 = 100.0;
    const CELL: f32 = 20.0;
    const BOTTOM: f32 = 300.0; // 10 行

    #[test]
    fn inside_text_area_never_scrolls() {
        assert_eq!(edge_speed(TOP, TOP, BOTTOM, CELL), 0.0);
        assert_eq!(edge_speed(200.0, TOP, BOTTOM, CELL), 0.0);
        assert_eq!(edge_speed(BOTTOM, TOP, BOTTOM, CELL), 0.0);
        // 文字区高度异常或 NaN 时也不滚。
        assert_eq!(edge_speed(50.0, 100.0, 100.0, CELL), 0.0);
        assert_eq!(edge_speed(f32::NAN, TOP, BOTTOM, CELL), 0.0);
    }

    #[test]
    fn directions_follow_top_and_bottom_edges() {
        // 上沿以上：正数（往上看历史）；哪怕刚进 8px 内边距也能触发。
        assert!(edge_speed(TOP - 1.0, TOP, BOTTOM, CELL) > 0.0);
        assert!(edge_speed(TOP - 8.0, TOP, BOTTOM, CELL) > 0.0);
        // 下沿以下：负数（往下回底部）。
        assert!(edge_speed(BOTTOM + 1.0, TOP, BOTTOM, CELL) < 0.0);
        assert!(edge_speed(BOTTOM + 8.0, TOP, BOTTOM, CELL) < 0.0);
    }

    #[test]
    fn farther_from_edge_is_faster_within_bounds() {
        let near = edge_speed(TOP - 1.0, TOP, BOTTOM, CELL);
        let mid = edge_speed(TOP - CELL * 2.5, TOP, BOTTOM, CELL);
        let cap = edge_speed(TOP - CELL * RAMP_CELLS, TOP, BOTTOM, CELL);
        let far = edge_speed(TOP - CELL * 20.0, TOP, BOTTOM, CELL);
        assert!(near >= MIN_LINES_PER_SEC && near < mid && mid < cap);
        assert_eq!(cap, MAX_LINES_PER_SEC);
        assert_eq!(far, MAX_LINES_PER_SEC);

        // 下沿对称。
        assert_eq!(
            edge_speed(BOTTOM + CELL * RAMP_CELLS, TOP, BOTTOM, CELL),
            -MAX_LINES_PER_SEC
        );
        assert_eq!(
            edge_speed(BOTTOM + CELL * 30.0, TOP, BOTTOM, CELL),
            -MAX_LINES_PER_SEC
        );
    }

    #[test]
    fn elapsed_time_scaling_is_capped() {
        assert!((scaled_lines(60.0, 1.0 / 60.0) - 1.0).abs() < 1e-4);
        assert!((scaled_lines(60.0, MAX_FRAME_SECS) - 3.0).abs() < 1e-4);
        // 卡顿 5 秒也只按 MAX_FRAME_SECS 折算。
        assert!((scaled_lines(60.0, 5.0) - 60.0 * MAX_FRAME_SECS).abs() < 1e-4);
        assert_eq!(scaled_lines(60.0, 0.0), 0.0);
        assert_eq!(scaled_lines(60.0, -1.0), 0.0);
    }

    #[test]
    fn fractional_lines_accumulate_and_clear_on_reversal() {
        let mut rem = 0.0;
        let mut total = 0;
        for _ in 0..8 {
            total += take_whole_lines(&mut rem, 0.25);
        }
        assert_eq!(total, 2);
        assert!(rem.abs() < 1e-5);

        // 攒到 0.75 后反向，旧余数清空，避免第一帧发滞。
        assert_eq!(take_whole_lines(&mut rem, 0.75), 0);
        assert_eq!(take_whole_lines(&mut rem, -0.6), 0);
        assert_eq!(take_whole_lines(&mut rem, -0.5), -1);
    }

    #[test]
    fn four_stop_conditions_are_all_enforced() {
        // 1. 不在拖选中。
        assert!(should_stop(false, TOP - 40.0, TOP, BOTTOM, CELL, 10, 50));
        // 2. 指针回到文字区。
        assert!(should_stop(true, 150.0, TOP, BOTTOM, CELL, 10, 50));
        // 3. 往上滚但已到回滚顶部（含备用屏 history_size == 0）。
        assert!(should_stop(true, TOP - 40.0, TOP, BOTTOM, CELL, 50, 50));
        assert!(should_stop(true, TOP - 40.0, TOP, BOTTOM, CELL, 0, 0));
        // 4. 往下滚但已在底部。
        assert!(should_stop(true, BOTTOM + 40.0, TOP, BOTTOM, CELL, 0, 50));
        // 合法可滚情形返回 false。
        assert!(!should_stop(true, TOP - 40.0, TOP, BOTTOM, CELL, 10, 50));
        assert!(!should_stop(true, BOTTOM + 40.0, TOP, BOTTOM, CELL, 10, 50));
    }

    #[test]
    fn plan_tick_accumulates_fractional_scroll_and_stops_at_history_top() {
        let mut state = SelectScroll::default();
        let mut offset = 0usize;
        let history = 5usize;
        let dt = 1.0 / 60.0;
        let mut frames = 0;
        loop {
            match state.plan_tick(true, TOP - 2.0, TOP, BOTTOM, CELL, offset, history, dt) {
                Tick::Stop => break,
                Tick::Scroll { lines, more } => {
                    assert!(lines >= 0);
                    offset += lines as usize;
                    frames += 1;
                    assert!(frames < 200, "should reach top quickly");
                    if !more {
                        break;
                    }
                }
            }
        }
        assert_eq!(offset, history);
        // 到顶后再问直接 Stop。
        assert_eq!(
            state.plan_tick(true, TOP - 2.0, TOP, BOTTOM, CELL, offset, history, dt),
            Tick::Stop
        );
        // 拖到下沿以下又能往下滚回底部。
        assert!(matches!(
            state.plan_tick(
                true,
                BOTTOM + CELL * RAMP_CELLS,
                TOP,
                BOTTOM,
                CELL,
                offset,
                history,
                MAX_FRAME_SECS
            ),
            Tick::Scroll { lines, more: true } if lines == -3
        ));
    }
}
