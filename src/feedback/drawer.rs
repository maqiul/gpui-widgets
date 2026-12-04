//! 抽屉：从右侧（或左侧）滑出的覆盖面板，半透明遮罩，点击遮罩或 ✕ 关闭。
//!
//! 与 Modal 相同：应在根视图中、滚动容器之外渲染（作为最后一个子元素），
//! `deferred` 保证其绘制在所有内容之上。

use std::rc::Rc;

use gpui::{
    AnyElement, App, CursorStyle, ElementId, IntoElement, MouseButton, ParentElement, Pixels,
    RenderOnce, Role, SharedString, Window, deferred, div, prelude::*, px,
};

use crate::theme::metric::{DrawerMetric, drawer_style};
use crate::{
    a11y::{self, Semantics},
    controls::scrollbar::VerticalScroll,
    feedback::focus_scope::{
        OverlayCloser, OverlayInitialFocus, RenderOnceElement, focus_scope,
        overlay_instance_index,
    },
    motion, theme,
};

/// 抽屉弹出方向
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum DrawerPlacement {
    #[default]
    Right,
    Left,
}

/// 抽屉（默认右侧，可 `.placement(DrawerPlacement::Left)`）。
///
/// ```ignore
/// // render 中（根视图最后、滚动容器之外）：
/// if self.drawer_open {
///     let entity = cx.entity();
///     root = root.child(
///         Drawer::new("筛选条件")
///             .on_close(move |_, cx| {
///                 entity.update(cx, |this, cx| { this.drawer_open = false; cx.notify(); });
///             })
///             .child(div().child("抽屉内容"))
///             .footer(Button::new("应用").primary()),
///     );
/// }
/// ```
pub struct Drawer {
    title: SharedString,
    id: Option<SharedString>,
    children: Vec<AnyElement>,
    footer: Option<AnyElement>,
    width: Pixels,
    placement: DrawerPlacement,
    closable: bool,
    mask_closable: bool,
    keyboard_closable: bool,
    initial_focus: OverlayInitialFocus,
    on_close: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
}

impl Drawer {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            id: None,
            children: Vec::new(),
            footer: None,
            width: px(378.),
            placement: DrawerPlacement::default(),
            closable: true,
            mask_closable: true,
            keyboard_closable: true,
            initial_focus: OverlayInitialFocus::First,
            on_close: None,
        }
    }

    /// 实例唯一 id，用于派生关闭钮、滚动正文与遮罩的 element id。
    ///
    /// 不传则回退**标题**（`drawer-close-{key}-i{n}` / `drawer-body-{key}-i{n}` /
    /// `drawer-backdrop-{key}-i{n}`）。叠层抽屉即使标题相同也不会串层：每帧按渲染
    /// 顺序（= 叠放顺序）给同 key 实例分配稳定序号，✕ / 遮罩各关各层，正文滚动位置独立。
    /// 显式 id 仍建议传，便于宿主辨识派生 id。
    ///
    /// id 必须**跨帧稳定**：Drawer 是值组件、宿主每帧重建，自增计数器会让
    /// MouseDown 写入的状态在下一帧换 id 后丢失，点击彻底失效。
    pub fn id(mut self, id: impl Into<SharedString>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// 面板宽度，默认 378px（antd Drawer 默认宽）
    pub fn width(mut self, width: Pixels) -> Self {
        self.width = width;
        self
    }

    /// 弹出方向（默认右侧）
    pub fn placement(mut self, placement: DrawerPlacement) -> Self {
        self.placement = placement;
        self
    }

    /// 是否显示右上角 ✕（默认 true）
    pub fn closable(mut self, closable: bool) -> Self {
        self.closable = closable;
        self
    }

    /// 点击遮罩是否关闭（默认 true）
    pub fn mask_closable(mut self, mask_closable: bool) -> Self {
        self.mask_closable = mask_closable;
        self
    }

    /// Esc 是否关闭（默认 true）；仅最上层浮层响应
    pub fn keyboard_closable(mut self, closable: bool) -> Self {
        self.keyboard_closable = closable;
        self
    }

    /// 初始焦点：默认第一个可 Tab 控件，也可指定最后一个或固定句柄
    pub fn initial_focus(mut self, target: OverlayInitialFocus) -> Self {
        self.initial_focus = target;
        self
    }

    /// 关闭回调（点击遮罩、✕ 或 Esc 时触发）
    pub fn on_close(mut self, listener: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_close = Some(Rc::new(listener));
        self
    }

    /// 底部操作区（右对齐）
    pub fn footer(mut self, footer: impl IntoElement) -> Self {
        self.footer = Some(footer.into_any_element());
        self
    }
}

/// 派生关闭钮、滚动正文与遮罩的 element id（纯函数）：实例 id 优先，未传则回退标题；
/// `index` 区分同标题同帧叠层的多个实例（渲染顺序 = 叠放顺序）。
fn element_ids(id: Option<&str>, title: &str, index: usize) -> (String, String, String) {
    let key = id.unwrap_or(title);
    (
        format!("drawer-close-{key}-i{index}"),
        format!("drawer-body-{key}-i{index}"),
        format!("drawer-backdrop-{key}-i{index}"),
    )
}

impl ParentElement for Drawer {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl IntoElement for Drawer {
    type Element = RenderOnceElement<Self>;

    fn into_element(self) -> Self::Element {
        RenderOnceElement::new(self)
    }
}

impl RenderOnce for Drawer {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let m = theme::with(DrawerMetric::resolve);
        let style = theme::with(drawer_style);
        let placement = self.placement;
        let width = self.width;
        let (shadow, title_weight) =
            theme::with(|t| (t.shadow_secondary.0.clone(), t.font_weight_strong));
        let on_close = self.on_close.clone();
        let key = self.id.as_deref().unwrap_or(self.title.as_ref());
        let instance = overlay_instance_index(key, window, cx);
        let (close_id, body_id, backdrop_id) = element_ids(self.id.as_deref(), &self.title, instance);
        let dialog_id = format!("drawer-dialog-{key}-i{instance}");
        let dialog_semantics = Semantics::new(Role::Dialog, self.title.clone())
            .id(dialog_id.clone())
            .focusable(true);
        let closer = OverlayCloser::new(backdrop_id.clone(), window);
        let dismiss = closer.callback();
        let mut header = div()
            .flex()
            .flex_row()
            .items_center()
            .px(px(m.header_padding_inline))
            .py(px(m.header_padding_block))
            .border_b(px(m.border_width))
            .border_color(style.border);

        if self.closable && on_close.is_some() {
            let close = div()
                .id(ElementId::Name(close_id.clone().into()))
                .mr(px(m.close_gap))
                .w(px(m.close_size))
                .h(px(m.close_size))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(m.close_radius))
                .text_size(px(m.header_font_size))
                .line_height(px(m.header_font_size))
                .text_color(style.close)
                .cursor(CursorStyle::PointingHand)
                .hover(move |s| s.text_color(style.close_hover).bg(style.close_hover_bg))
                .active(move |s| s.bg(style.close_active_bg))
                .child("✕");
            let close = a11y::click_void(close, {
                let dismiss = dismiss.clone();
                move |window, cx| dismiss(window, cx)
            });
            let close = Semantics::new(Role::Button, "关闭抽屉")
                .id(close_id)
                .focusable(true)
                .apply(close);
            header = header.child(close);
        }

        header = header.child(
            div()
                .flex_1()
                .text_size(px(m.header_font_size))
                .line_height(px(m.header_line_height))
                .font_weight(gpui::FontWeight(title_weight))
                .text_color(style.text)
                .child(self.title.clone()),
        );

        let mut panel = div()
            .id(ElementId::Name(dialog_id.clone().into()))
            .flex()
            .flex_col()
            .w(self.width)
            .h_full()
            .bg(style.bg)
            .shadow(shadow)
            // 面板内的点击不冒泡到遮罩，避免误关闭
            .on_mouse_down(MouseButton::Left, |_, _, cx: &mut App| {
                cx.stop_propagation()
            })
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_row()
                    .child(VerticalScroll::new(
                        ElementId::Name(body_id.into()),
                        div()
                            .flex()
                            .flex_col()
                            .p(px(m.body_padding))
                            .children(self.children)
                            .into_any_element(),
                    )),
            );
        if let Some(footer) = self.footer {
            panel = panel.child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .px(px(m.footer_padding_inline))
                    .py(px(m.footer_padding_block))
                    .border_t(px(m.border_width))
                    .border_color(style.border)
                    .child(footer),
            );
        }
        let panel = dialog_semantics.apply(panel);
        let panel = motion::enter(
            format!("drawer-panel-enter-{dialog_id}"),
            panel,
            move |panel, progress| match placement {
                DrawerPlacement::Right => panel
                    .opacity(progress)
                    .mr(px(-(1.0 - progress) * f32::from(width))),
                DrawerPlacement::Left => panel
                    .opacity(progress)
                    .ml(px(-(1.0 - progress) * f32::from(width))),
            },
        );

        let mut backdrop = div()
            .id(ElementId::Name(backdrop_id.clone().into()))
            .absolute()
            .inset_0()
            // 阻断 hover/点击穿透到遮罩下层内容
            .occlude()
            .overflow_hidden()
            .bg(style.mask)
            .flex()
            .flex_row();
        backdrop = match self.placement {
            DrawerPlacement::Right => backdrop.justify_end(),
            DrawerPlacement::Left => backdrop.justify_start(),
        }
        .child(panel);
        if self.mask_closable && on_close.is_some() {
            backdrop = backdrop.on_mouse_down(MouseButton::Left, {
                let dismiss = dismiss.clone();
                move |_, window, cx| dismiss(window, cx)
            });
        }

        deferred(
            focus_scope(
                backdrop_id.clone(),
                self.title,
                motion::enter(backdrop_id, backdrop, |backdrop, progress| {
                    backdrop.opacity(progress)
                }),
                on_close,
                self.initial_focus,
                self.keyboard_closable,
                window,
                cx,
            )
            .into_any_element(),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::element_ids;

    #[test]
    fn drawer_id_default_derives_from_title() {
        let (close, body, backdrop) = element_ids(None, "传输列表", 0);
        assert_eq!(close, "drawer-close-传输列表-i0");
        assert_eq!(body, "drawer-body-传输列表-i0");
        assert_eq!(backdrop, "drawer-backdrop-传输列表-i0");
    }

    #[test]
    fn drawer_id_explicit_overrides_title() {
        let (close, body, backdrop) = element_ids(Some("sftp-3"), "传输列表", 0);
        assert_eq!(close, "drawer-close-sftp-3-i0");
        assert_eq!(body, "drawer-body-sftp-3-i0");
        assert_eq!(backdrop, "drawer-backdrop-sftp-3-i0");
    }

    #[test]
    fn drawer_id_stable_across_repeated_calls() {
        for _ in 0..3 {
            assert_eq!(
                element_ids(None, "详情", 0),
                element_ids(None, "详情", 0)
            );
        }
    }

    #[test]
    fn drawer_id_distinct_titles_do_not_collide() {
        let outer = element_ids(None, "连接管理器", 0);
        let inner = element_ids(None, "编辑连接", 0);
        assert_ne!(outer.0, inner.0);
        assert_ne!(outer.1, inner.1);
        assert_ne!(outer.2, inner.2);
    }

    #[test]
    fn drawer_id_three_ids_share_key_and_differ() {
        let (close, body, backdrop) = element_ids(Some("k"), "标题", 2);
        assert_eq!(close, "drawer-close-k-i2");
        assert_eq!(body, "drawer-body-k-i2");
        assert_eq!(backdrop, "drawer-backdrop-k-i2");
        assert_ne!(close, body);
        assert_ne!(body, backdrop);
        assert_ne!(close, backdrop);
    }

    #[test]
    fn drawer_id_body_unique_per_instance() {
        // 滚动正文 id 也须唯一，否则叠层抽屉共享滚动位置
        assert_ne!(element_ids(None, "甲", 0).1, element_ids(None, "乙", 0).1);
    }

    #[test]
    fn drawer_id_same_title_instances_do_not_collide() {
        let lower = element_ids(None, "详情", 0);
        let upper = element_ids(None, "详情", 1);
        assert_ne!(lower.0, upper.0);
        assert_ne!(lower.1, upper.1);
        assert_ne!(lower.2, upper.2);
    }
}
