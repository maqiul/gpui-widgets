//! 可取消、latest-wins 的远程搜索下拉框。

use std::{cell::Cell, future::Future, pin::Pin, rc::Rc, time::Duration};

use gpui::{
    AccessibleAction, App, Context, CursorStyle, ElementId, Entity, FocusHandle, Focusable,
    IntoElement, KeyDownEvent, ParentElement, Point, Render, Role, ScrollHandle, SharedString,
    Styled, Task, Window, div, prelude::*, px,
};

use crate::a11y::{self, Semantics};
use crate::{
    Button, Scrollbar, Spinner, TextInput,
    popup::anchored,
    text_input::{InputSize, InputStatus, InputVariant, apply_frame, hover_frame, state},
    theme,
};

/// 远程查询 future；丢弃其持有任务会取消尚未完成的查询。
pub type AsyncComboboxFuture =
    Pin<Box<dyn Future<Output = Result<Vec<SharedString>, SharedString>> + Send + 'static>>;

/// 远程查询函数。
pub type AsyncComboboxLoader = Rc<dyn Fn(SharedString) -> AsyncComboboxFuture + 'static>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RequestState {
    #[default]
    Idle,
    Debouncing,
    Loading,
    Ready,
    Error,
}

/// 远程搜索下拉框（Entity）。
///
/// ```ignore
/// let search = cx.new(|cx| {
///     AsyncCombobox::new(cx, move |query| {
///         Box::pin(async move {
///             Ok(vec![format!("{query} result").into()])
///         })
///     })
///     .debounce(Duration::from_millis(250))
///     .on_select(|item, _, cx| { /* 选中回调 */ })
/// });
/// ```
pub struct AsyncCombobox {
    input: Entity<TextInput>,
    loader: Option<AsyncComboboxLoader>,
    debounce: Duration,
    min_query_length: usize,
    items: Vec<SharedString>,
    selected: Option<SharedString>,
    placeholder: SharedString,
    open: bool,
    highlight: usize,
    request: RequestState,
    error: Option<SharedString>,
    generation: u64,
    scroll_handle: ScrollHandle,
    request_task: Option<Task<()>>,
    debounce_task: Option<Task<()>>,
    on_select: Option<Rc<dyn Fn(&SharedString, &mut Window, &mut App)>>,
    variant: InputVariant,
    status: InputStatus,
    size: InputSize,
    disabled: bool,
}

impl AsyncCombobox {
    pub fn new(
        cx: &mut Context<Self>,
        loader: impl Fn(SharedString) -> AsyncComboboxFuture + 'static,
    ) -> Self {
        let entity = cx.entity();
        let input = cx.new(|cx| {
            TextInput::new(cx).bare(true).on_change(move |text, _, cx| {
                let _ = entity.update(cx, |this, cx| this.query_changed(text.to_string(), cx));
            })
        });
        Self {
            input,
            loader: Some(Rc::new(loader)),
            debounce: Duration::from_millis(250),
            min_query_length: 1,
            items: Vec::new(),
            selected: None,
            placeholder: "输入以搜索…".into(),
            open: false,
            highlight: 0,
            request: RequestState::Idle,
            error: None,
            generation: 0,
            scroll_handle: ScrollHandle::new(),
            request_task: None,
            debounce_task: None,
            on_select: None,
            variant: InputVariant::default(),
            status: InputStatus::default(),
            size: InputSize::default(),
            disabled: false,
        }
    }

    pub fn variant(mut self, variant: InputVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn status(mut self, status: InputStatus) -> Self {
        self.status = status;
        self
    }

    pub fn size(mut self, size: InputSize) -> Self {
        self.size = size;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// 输入停止后才发起查询，默认 250ms；零表示立即查询。
    pub fn debounce(mut self, debounce: Duration) -> Self {
        self.debounce = debounce;
        self
    }

    /// 达到多少个 Unicode 字符才查询，默认 1；0 允许空查询。
    pub fn min_query_length(mut self, length: usize) -> Self {
        self.min_query_length = length;
        self
    }

    pub fn on_select(
        mut self,
        listener: impl Fn(&SharedString, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_select = Some(Rc::new(listener));
        self
    }

    pub fn text(&self, cx: &App) -> String {
        self.input.read(cx).text().to_string()
    }

    pub fn selected(&self) -> Option<&SharedString> {
        self.selected.as_ref()
    }

    /// 程序化写入并按当前防抖策略查询；写入本身不会触发 `on_select`。
    pub fn set_text(
        &mut self,
        text: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = text.into();
        let query = text.to_string();
        self.input
            .update(cx, |input, cx| input.set_text_silent(text, cx));
        self.query_changed(query, cx);
        self.input.focus_handle(cx).focus(window, cx);
    }

    /// 重试当前查询，绕过防抖等待。
    pub fn retry(&mut self, cx: &mut Context<Self>) {
        let query = self.text(cx);
        self.start_request(query, cx);
    }

    fn cancel_pending(&mut self) {
        self.debounce_task = None;
        self.request_task = None;
        self.generation = next_generation(self.generation);
    }

    fn query_changed(&mut self, query: String, cx: &mut Context<Self>) {
        self.selected = None;
        self.schedule_query(query, cx);
    }

    fn schedule_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.cancel_pending();
        self.items.clear();
        self.error = None;
        self.highlight = 0;
        self.open = true;
        self.scroll_handle.set_offset(Point::new(px(0.), px(0.)));
        if !should_query(&query, self.min_query_length) {
            self.request = RequestState::Idle;
            cx.notify();
            return;
        }
        if self.debounce.is_zero() {
            self.start_request(query, cx);
            return;
        }

        self.request = RequestState::Debouncing;
        let generation = self.generation;
        let delay = self.debounce;
        self.debounce_task = Some(cx.spawn(async move |entity, cx| {
            cx.background_executor().timer(delay).await;
            if let Some(entity) = entity.upgrade() {
                entity.update(cx, |this, cx| {
                    if this.generation == generation {
                        this.start_request(query, cx);
                    }
                });
            }
        }));
        cx.notify();
    }

    fn start_request(&mut self, query: String, cx: &mut Context<Self>) {
        self.cancel_pending();
        if self.disabled || !should_query(&query, self.min_query_length) {
            self.request = RequestState::Idle;
            cx.notify();
            return;
        }
        let Some(loader) = self.loader.clone() else {
            return;
        };
        self.open = true;
        self.request = RequestState::Loading;
        self.error = None;
        self.items.clear();
        self.highlight = 0;
        self.scroll_handle.set_offset(Point::new(px(0.), px(0.)));
        let generation = self.generation;
        let future = loader(query.into());
        let task = cx.background_executor().spawn(future);
        self.request_task = Some(cx.spawn(async move |entity, cx| {
            let result = task.await;
            if let Some(entity) = entity.upgrade() {
                entity.update(cx, |this, cx| {
                    this.finish_request(generation, result, cx);
                });
            }
        }));
        cx.notify();
    }

    fn finish_request(
        &mut self,
        generation: u64,
        result: Result<Vec<SharedString>, SharedString>,
        cx: &mut Context<Self>,
    ) {
        let Some(result) = accept_result(self.generation, generation, result) else {
            return;
        };
        self.request_task = None;
        match result {
            Ok(items) => {
                self.items = items;
                self.highlight = 0;
                self.request = RequestState::Ready;
                self.error = None;
            }
            Err(error) => {
                self.items.clear();
                self.request = RequestState::Error;
                self.error = Some(error);
            }
        }
        cx.notify();
    }

    fn select(&mut self, item: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_pending();
        self.selected = Some(item.clone());
        self.open = false;
        self.input
            .update(cx, |input, cx| input.set_text_silent(item, cx));
        if let Some(on_select) = self.on_select.clone() {
            on_select(self.selected.as_ref().expect("selected above"), window, cx);
        }
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.cancel_pending();
        self.open = false;
        self.request = RequestState::Idle;
        cx.notify();
    }

    fn set_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.disabled || self.open == open {
            return;
        }
        if open {
            let query = self.text(cx);
            self.schedule_query(query, cx);
        } else {
            self.close(cx);
        }
        self.input.focus_handle(cx).focus(window, cx);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "down" if !self.open => {
                self.set_open(true, window, cx);
                cx.stop_propagation();
            }
            "down" | "up" if self.open => {
                if self.request == RequestState::Ready && !self.items.is_empty() {
                    self.highlight = next_highlight(
                        self.items.len(),
                        self.highlight,
                        event.keystroke.key == "down",
                    );
                    self.scroll_handle.scroll_to_item(self.highlight);
                    cx.notify();
                }
                cx.stop_propagation();
            }
            "enter" if self.open => {
                if self.request == RequestState::Error {
                    self.retry(cx);
                } else if self.request == RequestState::Ready
                    && let Some(item) = self.items.get(self.highlight).cloned()
                {
                    self.select(item, window, cx);
                }
                cx.stop_propagation();
            }
            "escape" if self.open => {
                self.close(cx);
                cx.stop_propagation();
            }
            "tab" if self.open => {
                self.close(cx);
            }
            _ => {}
        }
    }

    fn on_home(
        &mut self,
        _: &crate::input::text_input::Home,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open && self.request == RequestState::Ready && !self.items.is_empty() {
            self.highlight = 0;
            self.scroll_handle.scroll_to_item(0);
            cx.notify();
            cx.stop_propagation();
        }
    }

    fn on_end(
        &mut self,
        _: &crate::input::text_input::End,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open && self.request == RequestState::Ready && !self.items.is_empty() {
            self.highlight = self.items.len().saturating_sub(1);
            self.scroll_handle.scroll_to_item(self.highlight);
            cx.notify();
            cx.stop_propagation();
        }
    }
}

impl Render for AsyncCombobox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.input.focus_handle(cx).is_focused(window);
        let placeholder = self.placeholder.clone();
        let (variant, status, size, disabled) =
            (self.variant, self.status, self.size, self.disabled);
        self.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder.clone());
            input.set_form_state(variant, status, size, disabled, cx);
        });

        let show_menu = self.open && !disabled;
        let style = theme::with(|t| state(variant, status, size, t, false, focused, disabled));
        let hover_style = theme::with(|t| state(variant, status, size, t, true, false, disabled));
        let gap = theme::with(|t| t.padding_xxs);
        let suppress_toggle: Rc<Cell<bool>> = Rc::new(Cell::new(false));
        let mut trigger = div()
            .flex()
            .items_center()
            .gap(px(gap))
            .w_full()
            .overflow_hidden()
            .line_height(px(style.line_height))
            .text_size(px(style.font_size))
            .text_color(style.fg)
            .px(px(style.padding_inline))
            .py(px(style.padding_block))
            .child(div().flex_1().min_w(px(0.)).child(self.input.clone()));
        trigger = apply_frame(trigger, &style);
        trigger = hover_frame(trigger, &hover_style, focused);
        let trigger_id = format!("async-combobox-trigger-{:?}", cx.entity_id());
        let mut trigger = trigger.id(ElementId::Name(trigger_id.clone().into()));
        if disabled {
            trigger = trigger.cursor(CursorStyle::Arrow);
        } else {
            let entity = cx.entity();
            let suppress = suppress_toggle.clone();
            trigger = trigger.cursor(CursorStyle::IBeam);
            trigger = a11y::click_void(trigger, move |window, cx| {
                if suppress.take() {
                    return;
                }
                entity.update(cx, |this, cx| this.set_open(!this.open, window, cx));
            });
        }
        let semantics = Semantics::new(Role::ComboBox, "远程搜索")
            .id(trigger_id.clone())
            .value(self.input.read(cx).a11y_value())
            .placeholder(placeholder)
            .expanded(show_menu)
            .disabled(disabled)
            .invalid(status == InputStatus::Error)
            .focusable(!disabled);
        let trigger = if !disabled {
            trigger.track_focus(&self.input.focus_handle(cx))
        } else {
            trigger
        };
        let mut trigger = self.input.update(cx, |input, cx| {
            input.with_a11y_actions(semantics.apply(trigger), cx)
        });
        if !disabled {
            let entity = cx.entity();
            trigger = trigger
                .on_a11y_action(AccessibleAction::Expand, {
                    let entity = entity.clone();
                    move |_, window, cx| {
                        let _ = entity.update(cx, |this, cx| this.set_open(true, window, cx));
                    }
                })
                .on_a11y_action(AccessibleAction::Collapse, {
                    move |_, window, cx| {
                        let _ = entity.update(cx, |this, cx| this.set_open(false, window, cx));
                    }
                });
        }

        let mut popup = None;
        if show_menu {
            let entity_id = format!("async-combobox-{:?}", cx.entity_id());
            let scroll_handle = self.scroll_handle.clone();
            let menu_style = theme::with(crate::selection::select::menu_state);
            let menu_max_height =
                theme::with(|t| crate::theme::metric::command_palette_metric(t).list_max_height);
            let mut menu = div()
                .w_full()
                .max_h(px(menu_max_height))
                .overflow_hidden()
                .occlude()
                .py(px(menu_style.padding))
                .rounded(px(menu_style.radius))
                .border_1()
                .border_color(theme::border())
                .bg(menu_style.bg)
                .shadow_lg()
                .flex()
                .flex_row()
                .on_mouse_down_out({
                    let entity = cx.entity();
                    let suppress = suppress_toggle.clone();
                    move |_, _, cx| {
                        suppress.set(true);
                        entity.update(cx, |this, cx| this.close(cx));
                    }
                });
            let mut body = Semantics::new(Role::ListBox, "远程搜索建议")
                .id(format!("{entity_id}-list"))
                .apply(
                    div()
                        .id(ElementId::Name(format!("{entity_id}-list").into()))
                        .flex_1()
                        .min_w(px(0.))
                        .min_h(px(0.))
                        .overflow_y_scroll()
                        .track_scroll(&scroll_handle),
                );

            if self.request == RequestState::Ready {
                for (ix, item) in self.items.iter().enumerate() {
                    let entity = cx.entity();
                    let item = item.clone();
                    let selected = self.selected.as_ref() == Some(&item);
                    let (option, option_active) = theme::with(|t| {
                        (
                            crate::selection::select::option_state(t, selected, false, false),
                            crate::selection::select::option_state(t, selected, true, false),
                        )
                    });
                    let mut row = div()
                        .id(ElementId::Name(format!("{entity_id}-item-{ix}").into()))
                        .flex()
                        .flex_row()
                        .items_center()
                        .min_h(px(option.height))
                        .px(px(option.padding_inline))
                        .py(px(option.padding_block))
                        .rounded(px(option.radius))
                        .text_size(px(option.font_size))
                        .line_height(px(option.line_height))
                        .text_color(option.fg)
                        .font_weight(option.font_weight)
                        .cursor(CursorStyle::PointingHand)
                        .hover(move |style| style.bg(option_active.bg).text_color(option_active.fg))
                        .child(item.clone());
                    if ix == self.highlight {
                        row = row.bg(option_active.bg).text_color(option_active.fg);
                        row = row.aria_active_descendant();
                    } else if selected {
                        row = row.bg(option.bg);
                    }
                    row = Semantics::new(Role::ListBoxOption, item.clone())
                        .id(format!("{entity_id}-item-{ix}"))
                        .selected(selected)
                        .position(ix + 1, self.items.len())
                        .apply(row);
                    body = body.child(a11y::click_void(row, move |window, cx| {
                        entity.update(cx, |this, cx| this.select(item.clone(), window, cx));
                    }));
                }
                if self.items.is_empty() {
                    body = body.child(status_row(&entity_id, "empty", "无匹配项", false));
                }
            } else {
                let (kind, message) = match self.request {
                    RequestState::Debouncing => ("debouncing", "等待输入…"),
                    RequestState::Loading => ("loading", "正在搜索…"),
                    RequestState::Error => {
                        ("error", self.error.as_deref().unwrap_or("搜索失败，请重试"))
                    }
                    RequestState::Idle => ("idle", "请输入更多字符"),
                    RequestState::Ready => unreachable!("ready handled above"),
                };
                let row = status_row(&entity_id, kind, message, kind == "error");
                if kind == "error" {
                    let entity = cx.entity();
                    let retry = Button::new("重试")
                        .id(format!("{entity_id}-retry"))
                        .small()
                        .on_click(move |_, _, cx| {
                            entity.update(cx, |this, cx| this.retry(cx));
                        });
                    body = body.child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .p_3()
                            .child(row)
                            .child(retry),
                    );
                } else if matches!(
                    self.request,
                    RequestState::Debouncing | RequestState::Loading
                ) {
                    body = body.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .p_4()
                            .child(Spinner::new().size(px(16.)))
                            .child(row),
                    );
                } else {
                    body = body.child(div().p_3().flex().justify_center().child(row));
                }
            }
            menu = menu.child(body).child(Scrollbar::vertical(
                ElementId::Name(format!("{entity_id}-scrollbar").into()),
                scroll_handle,
            ));
            popup = Some(menu);
        }

        let mut root = div()
            .id(ElementId::Name(
                format!("async-combobox-{:?}", cx.entity_id()).into(),
            ))
            .w_full();
        if !disabled {
            root = root
                .capture_key_down(cx.listener(Self::on_key_down))
                .capture_action(cx.listener(Self::on_home))
                .capture_action(cx.listener(Self::on_end));
        }
        root.child(anchored(trigger.into_any_element(), popup))
    }
}

fn status_row(entity_id: &str, kind: &str, message: &str, error: bool) -> impl IntoElement {
    Semantics::new(Role::Status, message.to_string())
        .id(format!("{entity_id}-{kind}"))
        .apply(
            div()
                .id(ElementId::Name(format!("{entity_id}-{kind}").into()))
                .px_3()
                .py_2()
                .text_sm()
                .text_color(if error {
                    theme::danger()
                } else {
                    theme::text_secondary()
                })
                .child(message.to_string()),
        )
}

impl Focusable for AsyncCombobox {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

fn next_generation(current: u64) -> u64 {
    current.wrapping_add(1)
}

fn should_query(query: &str, minimum: usize) -> bool {
    query.chars().count() >= minimum
}

fn accept_result(
    current: u64,
    incoming: u64,
    result: Result<Vec<SharedString>, SharedString>,
) -> Option<Result<Vec<SharedString>, SharedString>> {
    (current == incoming).then_some(result)
}

fn next_highlight(len: usize, current: usize, forward: bool) -> usize {
    if len == 0 {
        return 0;
    }
    let current = current.min(len - 1);
    if forward {
        (current + 1) % len
    } else {
        (current + len - 1) % len
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn async_combobox_latest_generation_wins() {
        let current = next_generation(7);
        assert_eq!(current, 8);
        assert!(accept_result(current, 7, Ok(vec!["stale".into()])).is_none());
        assert!(accept_result(current, 8, Ok(vec!["latest".into()])).is_some());
        assert_eq!(next_generation(u64::MAX), 0);
    }

    #[test]
    fn async_combobox_stale_success_and_error_are_ignored() {
        assert!(accept_result(9, 8, Ok(vec!["stale success".into()])).is_none());
        assert!(accept_result(9, 8, Err("stale error".into())).is_none());
    }

    #[test]
    fn async_combobox_current_success_and_error_are_accepted() {
        let success = accept_result(9, 9, Ok(vec!["latest".into()]));
        assert_eq!(success, Some(Ok(vec!["latest".into()])));
        let failure = accept_result(9, 9, Err("network".into()));
        assert_eq!(failure, Some(Err("network".into())));
    }

    #[test]
    fn async_combobox_minimum_query_uses_unicode_characters() {
        assert!(!should_query("", 1));
        assert!(!should_query("a", 2));
        assert!(should_query("ab", 2));
        assert!(should_query("搜索", 2));
        assert!(should_query("", 0));
    }

    #[test]
    fn async_combobox_highlight_wraps_and_clamps() {
        assert_eq!(next_highlight(3, 0, true), 1);
        assert_eq!(next_highlight(3, 2, true), 0);
        assert_eq!(next_highlight(3, 2, false), 1);
        assert_eq!(next_highlight(3, 0, false), 2);
        assert_eq!(next_highlight(0, 9, true), 0);
        assert_eq!(next_highlight(0, 9, false), 0);
        assert_eq!(next_highlight(3, 9, true), 0);
    }

    #[test]
    fn async_combobox_request_state_defaults_to_idle() {
        assert_eq!(RequestState::default(), RequestState::Idle);
    }
}
