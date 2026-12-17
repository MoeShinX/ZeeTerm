//! AI 对话消息区的「按用户意图自动跟到底部」状态机与 GPUI `prepaint` 包装元素（U76）。
//!
//! 为什么不能在 100ms 节拍里用几何位置 `at_bottom()` 决定是否调用一次 `scroll_to_bottom()`：
//! `gpui-base` 的 `TextView::markdown` 对所有流式追加（`append == true`）及超过 4 KiB 的文本
//! 都在后台线程异步解析 Markdown。节拍里调用 `scroll_to_bottom()` 后，下一帧（Frame A）容器
//! 高度仍是旧值，`div.rs` 的 `clamp_scroll_position` 会用 `mem::take` 把一次性的
//! `scroll_to_bottom` 标志消费掉；几毫秒后后台解析完成（Frame B）撑高内容时，标志已被清掉，
//! 滚动位置停在旧底端，只要单次增长 >= 24px，下一拍的 `at_bottom()` 就会误判为用户主动上滚，
//! 从此永久停止跟随。
//!
//! 本模块改为维护显式的跟随意图 [`FollowScroll`]，并通过 [`FollowScrollFrame`] 在**每一帧**
//! 消息区 `prepaint` 前后同步：
//! - 只要用户意图仍是「跟随」，每一帧（包括异步 Markdown 解析完成、展开块、拉高输入框、
//!   窗口缩窄导致的重排帧）都会在 `clamp_scroll_position` 之前保持 `scroll_to_bottom()` 生效；
//! - 只有用户主动往上滚（滚轮、触控板、键盘翻页、拖动滚动条 / 直接改偏移）才会把跟随关掉；
//! - 用户滚回到底部附近、点「回到底部」、发新消息或切对话时恢复跟随。

use std::cell::RefCell;
use std::rc::Rc;

use ::gpui::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, Pixels, ScrollHandle, WeakEntity, Window,
};

use super::AgentChatDemo;

/// 离底部的像素阈值：用户手动向下滚进此距离内视为「回到底部」；
/// 不跟随且离底部达到或超过此距离时才显示「回到底部」按钮。
pub(super) const BOTTOM_TOLERANCE: f32 = 24.0;

/// 过滤浮点舍入误差的极小像素阈值。
const EPSILON: f32 = 0.5;

/// 按用户意图驱动的自动跟底状态机（纯逻辑，可直接单测）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FollowScroll {
    /// 当前是否处于「自动跟到底部」模式（默认 `true`）。
    following: bool,
    /// 上一帧 `message_area` 完成 `clamp_scroll_position` 后的 `offset.y`（<= 0）。
    last_offset_y: f32,
    /// 上一帧 `message_area` 完成布局后的 `max_offset.y`（>= 0）。
    last_max_y: f32,
    /// 上一次向界面报告的「是否应显示回到底部按钮（不看消息是否为空）」状态，
    /// 用于在异步高度变化导致跨过阈值时只触发一次 `cx.notify()`，不死循环重绘。
    last_detached_away: bool,
    /// 本帧是否有显式 `jump_to_bottom()` 请求：避免同一帧里残余的 `last_offset_y` 差异误把显式跳底吞掉。
    pending_jump: bool,
}

impl Default for FollowScroll {
    fn default() -> Self {
        Self::new()
    }
}

impl FollowScroll {
    pub(super) fn new() -> Self {
        Self {
            following: true,
            last_offset_y: 0.0,
            last_max_y: 0.0,
            last_detached_away: false,
            pending_jump: false,
        }
    }

    /// 当前是否处于自动跟随模式。
    pub(super) fn is_following(&self) -> bool {
        self.following
    }

    /// 给定 `(offset_y, max_y)` 是否位于底部容差内（内容未溢出视为在底部；
    /// `offset_y < -max_y` 表示向下滚轮在 `clamp_scroll_position` 前越过底端，同样视为已到底部）。
    pub(super) fn is_near_bottom(offset_y: f32, max_y: f32) -> bool {
        max_y <= 1.0 || (offset_y + max_y) < BOTTOM_TOLERANCE
    }

    /// 是否应该显示「回到底部」按钮：仅在**不跟随**、有消息、且确实不在底部时显示。
    pub(super) fn show_back_to_bottom(
        &self,
        offset_y: f32,
        max_y: f32,
        has_messages: bool,
    ) -> bool {
        !self.following && has_messages && !Self::is_near_bottom(offset_y, max_y)
    }

    /// 用户动作显式要求跟到底部（发新消息、点「回到底部」、新对话、打开/继续历史等）。
    pub(super) fn jump_to_bottom(&mut self) {
        self.following = true;
        self.pending_jump = true;
    }

    /// 用户触发滚轮 / 触控板滚动事件（GPUI 约定：`delta_y > 0` 向上滚，`delta_y < 0` 向下滚）。
    /// 返回跟随状态是否发生变化。
    ///
    /// 向上滚立即退出跟随；向下滚若当前偏移已经落进底部容差则立即恢复（若内置滚动还没把本次增量
    /// 应用到 `ScrollHandle`，下一帧 [`Self::before_prepaint`] 也会按实际新偏移恢复，避免重复叠加增量）。
    pub(super) fn on_user_wheel(&mut self, delta_y: f32, offset_y: f32, max_y: f32) -> bool {
        if max_y <= 1.0 {
            return false;
        }
        let before = self.following;
        if delta_y > EPSILON {
            // 向上滚立即退出跟随，避免平滑触控板小步上滚在下一帧被拉回底部。
            self.following = false;
            self.pending_jump = false;
        } else if delta_y < -EPSILON && Self::is_near_bottom(offset_y, max_y) {
            self.following = true;
        }
        self.following != before
    }

    /// 用户通过键盘翻页（PageUp / PageDown / Home / End）主动滚动到新的偏移。
    /// 返回跟随状态是否发生变化。
    pub(super) fn on_user_scroll_to(&mut self, new_offset_y: f32, max_y: f32, up: bool) -> bool {
        if max_y <= 1.0 {
            return false;
        }
        let before = self.following;
        if up && !Self::is_near_bottom(new_offset_y, max_y) {
            self.following = false;
        } else if !up && Self::is_near_bottom(new_offset_y, max_y) {
            self.following = true;
        }
        self.following != before
    }

    /// 每一帧消息区 `prepaint`（即 `clamp_scroll_position`）**之前**调用。
    ///
    /// 返回 `(should_pin_bottom, state_changed)`：
    /// - 若两帧之间 `offset_y` 自己往上走了（例如拖动滚动条、外部 `set_offset` 或漏掉的输入），
    ///   认定为用户主动上滚并立刻停止跟随，不把用户拉回底部；
    /// - 若用户没往上滚且仍处于跟随状态，返回 `should_pin_bottom = true`，让本帧无论内容
    ///   是否因为异步 Markdown 解析、块展开、输入框拉高或窗口缩窄而长高，都能在同一帧贴底；
    /// - 若此前未跟随但两帧之间用户向下滚回了底部容差内，则恢复跟随。
    pub(super) fn before_prepaint(
        &mut self,
        current_offset_y: f32,
        current_max_y: f32,
    ) -> (bool, bool) {
        let before = self.following;
        if self.pending_jump {
            self.pending_jump = false;
            self.following = true;
            return (true, self.following != before);
        }
        if self.following {
            // 内容自身长高只会增大 max_y，不会增大 offset_y；只有用户主动上滚才会让两帧间的
            // current_offset_y 大于上一帧 clamp 后的 last_offset_y。
            let moved_up = current_offset_y > self.last_offset_y + EPSILON;
            let away_from_bottom =
                current_max_y > 1.0 && (current_offset_y + current_max_y) > EPSILON;
            if moved_up && away_from_bottom {
                self.following = false;
            }
        } else {
            let moved_down = current_offset_y < self.last_offset_y - EPSILON;
            if moved_down && Self::is_near_bottom(current_offset_y, current_max_y) {
                self.following = true;
            }
        }
        (self.following, self.following != before)
    }

    /// 每一帧消息区 `prepaint` **之后**调用，记下本帧最终布局与 clamp 后的几何值。
    ///
    /// 返回「是否跨过了『应显示回到底部按钮』的状态边界」（需要补一帧 `cx.notify()` 刷新按钮）。
    pub(super) fn after_prepaint(&mut self, final_offset_y: f32, final_max_y: f32) -> bool {
        self.last_offset_y = final_offset_y;
        self.last_max_y = final_max_y;
        let detached_away = !self.following && !Self::is_near_bottom(final_offset_y, final_max_y);
        let changed = detached_away != self.last_detached_away;
        self.last_detached_away = detached_away;
        changed
    }
}

/// 零额外布局节点的 `prepaint` 包装元素：把 [`FollowScroll`] 的前后钩子紧贴在滚动容器的
/// `prepaint` 两侧，即使只有子实体（如异步 Markdown `TextViewState`）触发重绘也能稳定贴底。
pub(super) struct FollowScrollFrame {
    child: AnyElement,
    scroll: ScrollHandle,
    state: Rc<RefCell<FollowScroll>>,
    view: WeakEntity<AgentChatDemo>,
}

impl FollowScrollFrame {
    pub(super) fn new(
        child: impl IntoElement,
        scroll: ScrollHandle,
        state: Rc<RefCell<FollowScroll>>,
        view: WeakEntity<AgentChatDemo>,
    ) -> Self {
        Self {
            child: child.into_any_element(),
            scroll,
            state,
            view,
        }
    }
}

impl IntoElement for FollowScrollFrame {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for FollowScrollFrame {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let layout_id = self.child.request_layout(window, cx);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let cur_off = f32::from(self.scroll.offset().y);
        let cur_max = f32::from(self.scroll.max_offset().y);
        let (should_pin, mut changed) = self.state.borrow_mut().before_prepaint(cur_off, cur_max);
        if should_pin {
            self.scroll.scroll_to_bottom();
        }
        self.child.prepaint(window, cx);
        let final_off = f32::from(self.scroll.offset().y);
        let final_max = f32::from(self.scroll.max_offset().y);
        changed |= self.state.borrow_mut().after_prepaint(final_off, final_max);
        if changed {
            let view = self.view.clone();
            window.on_next_frame(move |_window, cx| {
                if let Some(view) = view.upgrade() {
                    view.update(cx, |_, cx| cx.notify());
                }
            });
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 模拟一帧：先走 `before_prepaint`，如果贴底则把 `offset` 置为 `-new_max_y`，否则按新上限 clamp，再走 `after_prepaint`。
    fn simulate_frame(
        follow: &mut FollowScroll,
        offset_y: &mut f32,
        old_max_y: f32,
        new_max_y: f32,
    ) -> bool {
        let (pin, _) = follow.before_prepaint(*offset_y, old_max_y);
        if pin {
            *offset_y = -new_max_y;
        } else {
            *offset_y = (*offset_y).clamp(-new_max_y, 0.0);
        }
        let _ = follow.after_prepaint(*offset_y, new_max_y);
        pin
    }

    #[test]
    fn user_scroll_up_stops_following_and_shows_back_to_bottom_when_away() {
        let mut f = FollowScroll::new();
        let mut off = 0.0;
        // 初始内容长到 300px：保持跟随并贴底。
        assert!(simulate_frame(&mut f, &mut off, 0.0, 300.0));
        assert_eq!(off, -300.0);
        assert!(f.is_following());
        assert!(!f.show_back_to_bottom(off, 300.0, true));

        // 用户向上滚轮 60px：立刻停止跟随，显示「回到底部」。
        assert!(f.on_user_wheel(60.0, off, 300.0));
        off += 60.0;
        assert!(!f.is_following());
        assert!(!simulate_frame(&mut f, &mut off, 300.0, 300.0));
        assert_eq!(off, -240.0);
        assert!(f.show_back_to_bottom(off, 300.0, true));
    }

    #[test]
    fn content_growth_never_cancels_following_and_stays_pinned_at_bottom() {
        let mut f = FollowScroll::new();
        let mut off = -32.0;
        let _ = f.after_prepaint(-32.0, 32.0);

        // 模拟异步 Markdown 解析在没有新 tick 的情况下把高度从 32 骤增到 129.5、355.5、644.5。
        for (old_max, new_max) in [(32.0, 129.5), (129.5, 355.5), (355.5, 644.5)] {
            assert!(
                simulate_frame(&mut f, &mut off, old_max, new_max),
                "内容异步长高（{old_max} -> {new_max}）不能打断跟随"
            );
            assert!(f.is_following());
            assert_eq!(off, -new_max);
            assert!(!f.show_back_to_bottom(off, new_max, true));
        }
    }

    #[test]
    fn content_growth_while_detached_keeps_user_position_unchanged() {
        let mut f = FollowScroll::new();
        let mut off = 0.0;
        simulate_frame(&mut f, &mut off, 0.0, 300.0);
        f.on_user_wheel(100.0, off, 300.0);
        off = -200.0;
        simulate_frame(&mut f, &mut off, 300.0, 300.0);

        // AI 继续输出，高度涨到 800px：不把用户拉回底部。
        assert!(!simulate_frame(&mut f, &mut off, 300.0, 800.0));
        assert!(!f.is_following());
        assert_eq!(off, -200.0);
        assert!(f.show_back_to_bottom(off, 800.0, true));
    }

    #[test]
    fn scrolling_back_near_bottom_or_jumping_resumes_following() {
        let mut f = FollowScroll::new();
        let mut off = 0.0;
        simulate_frame(&mut f, &mut off, 0.0, 500.0);

        // 上滚脱离底部。
        f.on_user_wheel(120.0, off, 500.0);
        off = -380.0;
        simulate_frame(&mut f, &mut off, 500.0, 500.0);
        assert!(!f.is_following());

        // 向下滚一部分但还离底 60px：仍不恢复跟随。
        off = -440.0;
        assert!(!f.on_user_wheel(-60.0, off, 500.0));
        assert!(!simulate_frame(&mut f, &mut off, 500.0, 500.0));
        assert!(!f.is_following());

        // 继续向下滚进 24px 容差内：恢复跟随。
        off = -490.0;
        assert!(f.on_user_wheel(-50.0, off, 500.0));
        assert!(f.is_following());
        assert!(simulate_frame(&mut f, &mut off, 500.0, 500.0));
        assert_eq!(off, -500.0);
        assert!(!f.show_back_to_bottom(off, 500.0, true));

        // 再次上滚脱离后，模拟发新消息 / 点「回到底部」：立刻恢复跟随并贴底。
        f.on_user_wheel(200.0, off, 500.0);
        off = -300.0;
        simulate_frame(&mut f, &mut off, 500.0, 500.0);
        assert!(!f.is_following());

        f.jump_to_bottom();
        assert!(f.is_following());
        assert!(simulate_frame(&mut f, &mut off, 500.0, 620.0));
        assert_eq!(off, -620.0);
    }

    #[test]
    fn non_wheel_scroll_up_and_down_detected_in_before_prepaint() {
        let mut f = FollowScroll::new();
        let mut off = 0.0;
        simulate_frame(&mut f, &mut off, 0.0, 500.0);
        assert_eq!(off, -500.0);

        // 模拟拖动滚动条 / 外部 set_offset 向上挪动 80px（不经过滚轮回调）。
        off = -420.0;
        assert!(!simulate_frame(&mut f, &mut off, 500.0, 500.0));
        assert!(!f.is_following());
        assert_eq!(off, -420.0);

        // 模拟拖动滚动条回到最底。
        off = -495.0;
        assert!(simulate_frame(&mut f, &mut off, 500.0, 500.0));
        assert!(f.is_following());
        assert_eq!(off, -500.0);
    }

    #[test]
    fn content_shrink_while_following_does_not_disable_follow() {
        let mut f = FollowScroll::new();
        let mut off = 0.0;
        simulate_frame(&mut f, &mut off, 0.0, 500.0);
        assert_eq!(off, -500.0);

        // 收起折叠块导致高度缩到 200px：本帧贴底到 -200，下一帧仍保持跟随。
        assert!(simulate_frame(&mut f, &mut off, 500.0, 200.0));
        assert_eq!(off, -200.0);
        assert!(f.is_following());
        assert!(simulate_frame(&mut f, &mut off, 200.0, 350.0));
        assert_eq!(off, -350.0);
        assert!(f.is_following());
    }

    #[test]
    fn keyboard_page_scroll_toggles_following_cleanly() {
        let mut f = FollowScroll::new();
        assert!(f.on_user_scroll_to(-300.0, 500.0, true));
        assert!(!f.is_following());
        assert!(!f.on_user_scroll_to(-400.0, 500.0, false));
        assert!(!f.is_following());
        assert!(f.on_user_scroll_to(-490.0, 500.0, false));
        assert!(f.is_following());
    }

    #[test]
    fn overscrolling_down_past_max_before_clamp_still_resumes_following() {
        let mut f = FollowScroll::new();
        let mut off = 0.0;
        simulate_frame(&mut f, &mut off, 0.0, 646.5);
        f.on_user_wheel(120.0, off, 646.5);
        off = -526.5;
        simulate_frame(&mut f, &mut off, 646.5, 646.5);
        assert!(!f.is_following());

        // GPUI 的 ScrollEvent 处理会先累加 `scroll_offset.y += delta_y`、到 prepaint 才 clamp，
        // 单次大幅向下滚轮会让 `off` 短暂越过 `-max_y`（-686.5 < -646.5），必须识别为已滚回底部。
        off = -686.5;
        assert!(f.on_user_wheel(-160.0, off, 646.5));
        assert!(f.is_following());
        assert!(simulate_frame(&mut f, &mut off, 646.5, 646.5));
        assert_eq!(off, -646.5);
    }
}
