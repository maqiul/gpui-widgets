//! 数据表格（稳定行 key + 自定义富单元格）。
//!
//! 与 [`Table`](crate::display::table::Table) 并存：`Table` 以行下标标识行，
//! `DataTable` 以调用方提供的 key 标识行，排序 / 筛选 / 分页后选中态仍跟随行，
//! 并把每列的渲染交给可选闭包，便于放徽标 / 头像 / 进度条等富内容。
//!
//! ```ignore
//! DataTable::new(
//!     "team",
//!     vec![
//!         DataColumn::new("姓名").width(px(140.)),
//!         DataColumn::new("状态").render(|row, _, _, _| {
//!             Badge::new(row.text(1)).into_any_element()
//!         }),
//!     ],
//!     vec![DataRow::new("u-1", ["张三", "在职"])],
//! )
//! .selected_keys(self.checked.clone())
//! .on_selected_keys(cx.listener(|this, keys: &Vec<SharedString>, _, cx| {
//!     this.checked = keys.clone();
//!     cx.notify();
//! }))
//! ```

use std::{
    collections::HashSet,
    rc::Rc,
};

use gpui::{
    AnyElement, App, CursorStyle, Div, ElementId, Entity, FocusHandle, IntoElement, Pixels,
    RenderOnce, Role, SharedString, Stateful, Toggled, Window, div, prelude::*, px,
};

use crate::{
    a11y::{self, Semantics},
    display::table::{
        border_color, cell_padding_inline, check_box, header_bg, header_color, next_sort,
        row_height, row_hover_bg, row_selected_bg, selection_column_width,
    },
    theme::{self, metric::TableMetric},
};

/// 列内对齐方式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DataColumnAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// 列定义：标题 + 可选宽度 / 对齐 / 排序 / 富单元格渲染。
#[derive(Clone)]
pub struct DataColumn {
    title: SharedString,
    width: Option<Pixels>,
    align: DataColumnAlign,
    sortable: bool,
    render: Option<Rc<dyn Fn(&DataRow, usize, &mut Window, &mut App) -> AnyElement>>,
}

impl DataColumn {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            width: None,
            align: DataColumnAlign::Left,
            sortable: false,
            render: None,
        }
    }

    /// 固定列宽；未设置宽度的列平分剩余空间。
    pub fn width(mut self, width: impl Into<Pixels>) -> Self {
        self.width = Some(width.into());
        self
    }

    pub fn align(mut self, align: DataColumnAlign) -> Self {
        self.align = align;
        self
    }

    /// 表头显示排序箭头，点击经 [`DataTable::on_sort`] 回传新的排序状态。
    pub fn sortable(mut self, sortable: bool) -> Self {
        self.sortable = sortable;
        self
    }

    /// 富单元格：拿到整行、行在当前可见顺序中的下标与窗口句柄，返回任意元素。
    ///
    /// 单元格内的交互元素（按钮 / 链接等）需要自行 `cx.stop_propagation()`，
    /// 否则点击会同时触发行点击。
    pub fn render(
        mut self,
        render: impl Fn(&DataRow, usize, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.render = Some(Rc::new(render));
        self
    }

    pub fn title(&self) -> &SharedString {
        &self.title
    }
}

/// 一行数据：稳定 key + 文本单元格（富内容由列渲染器生成）。
#[derive(Clone)]
pub struct DataRow {
    key: SharedString,
    cells: Vec<SharedString>,
}

impl DataRow {
    /// `key` 在同一表格内必须唯一；排序 / 筛选后复用同一 key 才能保持选中态。
    pub fn new(
        key: impl Into<SharedString>,
        cells: impl IntoIterator<Item = impl Into<SharedString>>,
    ) -> Self {
        Self {
            key: key.into(),
            cells: cells.into_iter().map(Into::into).collect(),
        }
    }

    pub fn key(&self) -> &SharedString {
        &self.key
    }

    /// 第 `column` 列的文本；越界返回空串。
    pub fn text(&self, column: usize) -> &str {
        self.cells.get(column).map(AsRef::as_ref).unwrap_or("")
    }

    pub fn cells(&self) -> &[SharedString] {
        &self.cells
    }

    fn label(&self) -> SharedString {
        if self.cells.is_empty() {
            return self.key.clone();
        }
        SharedString::from(
            self.cells
                .iter()
                .map(AsRef::as_ref)
                .collect::<Vec<&str>>()
                .join("，"),
        )
    }
}

/// 返回 `key` 在可见顺序中的下标。
pub fn data_table_key_index(keys: &[SharedString], key: &str) -> Option<usize> {
    keys.iter().position(|candidate| candidate.as_ref() == key)
}

/// 按方向键 / Home / End 计算可见顺序中的目标下标；空表返回 `None`。
pub fn data_table_navigation_target(
    keys: &[SharedString],
    current: Option<&str>,
    key: &str,
) -> Option<usize> {
    if keys.is_empty() {
        return None;
    }
    let len = keys.len();
    let current = current.and_then(|key| data_table_key_index(keys, key));
    match key.strip_prefix("arrow").unwrap_or(key) {
        "down" => Some(current.map_or(0, |index| (index + 1).min(len - 1))),
        "up" => Some(current.map_or(len - 1, |index| index.saturating_sub(1))),
        "home" => Some(0),
        "end" => Some(len - 1),
        _ => None,
    }
}

/// 切换单个 key 的选中态：已选则移除，未选则追加到末尾。
pub fn data_table_toggle_key(selected: &[SharedString], key: &str) -> Vec<SharedString> {
    let mut next = selected.to_vec();
    if let Some(index) = next
        .iter()
        .position(|candidate| candidate.as_ref() == key)
    {
        next.remove(index);
    } else {
        next.push(key.into());
    }
    next
}

/// 全选 / 取消全选只作用当前可见 key；被筛选隐藏的选中 key 原样保留。
pub fn data_table_toggle_visible(
    selected: &[SharedString],
    visible: &[SharedString],
) -> Vec<SharedString> {
    let selected_set: HashSet<&str> = selected.iter().map(AsRef::as_ref).collect();
    let all = !visible.is_empty()
        && visible
            .iter()
            .all(|key| selected_set.contains(key.as_ref()));
    if all {
        let visible_set: HashSet<&str> = visible.iter().map(AsRef::as_ref).collect();
        selected
            .iter()
            .filter(|key| !visible_set.contains(key.as_ref()))
            .cloned()
            .collect()
    } else {
        let mut next = selected.to_vec();
        for key in visible {
            if !next.iter().any(|candidate| candidate == key) {
                next.push(key.clone());
            }
        }
        next
    }
}

/// 行点击 / 键盘导航后的新选中集合（按 key 计算，与行号无关）。
///
/// 普通点击只选目标行；Shift 把锚点到目标之间的可见行并入现有选中；
/// Ctrl 切换目标行。Shift / Ctrl 路径保留当前被隐藏的选中行。
pub fn data_table_selection_after(
    selected: &[SharedString],
    visible: &[SharedString],
    target: &str,
    anchor: Option<&str>,
    shift: bool,
    ctrl: bool,
) -> Vec<SharedString> {
    let Some(target_index) = data_table_key_index(visible, target) else {
        return selected.to_vec();
    };
    if shift {
        let anchor_index = anchor
            .and_then(|anchor| data_table_key_index(visible, anchor))
            .unwrap_or(target_index);
        let (low, high) = (anchor_index.min(target_index), anchor_index.max(target_index));
        let selected_set: HashSet<&str> = selected.iter().map(AsRef::as_ref).collect();
        let mut next = selected.to_vec();
        for key in &visible[low..=high] {
            if !selected_set.contains(key.as_ref()) {
                next.push(key.clone());
            }
        }
        next
    } else if ctrl {
        data_table_toggle_key(selected, target)
    } else {
        vec![target.into()]
    }
}

/// 返回重复出现的行 key（按首次出现顺序），用于调试断言。
pub fn data_table_duplicate_keys(keys: &[SharedString]) -> Vec<SharedString> {
    let mut seen = HashSet::with_capacity(keys.len());
    let mut duplicates = Vec::new();
    for key in keys {
        if !seen.insert(key.as_ref()) && !duplicates.contains(key) {
            duplicates.push(key.clone());
        }
    }
    duplicates
}

/// 数据表格（稳定行 key + 自定义富单元格）。
#[derive(IntoElement)]
pub struct DataTable {
    id: ElementId,
    columns: Vec<DataColumn>,
    rows: Vec<DataRow>,
    striped: bool,
    bordered: bool,
    show_header: bool,
    empty: SharedString,
    selected: Option<SharedString>,
    selectable: bool,
    selected_keys: Vec<SharedString>,
    sort: Option<(usize, bool)>,
    on_row_click: Option<Rc<dyn Fn(&SharedString, &mut Window, &mut App)>>,
    on_sort: Option<Rc<dyn Fn(&(usize, bool), &mut Window, &mut App)>>,
    on_selected_keys: Option<Rc<dyn Fn(&Vec<SharedString>, &mut Window, &mut App)>>,
}

impl DataTable {
    pub fn new(
        id: impl Into<ElementId>,
        columns: impl IntoIterator<Item = DataColumn>,
        rows: impl IntoIterator<Item = DataRow>,
    ) -> Self {
        Self {
            id: id.into(),
            columns: columns.into_iter().collect(),
            rows: rows.into_iter().collect(),
            striped: false,
            bordered: false,
            show_header: true,
            empty: SharedString::from("暂无数据"),
            selected: None,
            selectable: false,
            selected_keys: Vec::new(),
            sort: None,
            on_row_click: None,
            on_sort: None,
            on_selected_keys: None,
        }
    }

    pub fn striped(mut self, striped: bool) -> Self {
        self.striped = striped;
        self
    }

    pub fn bordered(mut self) -> Self {
        self.bordered = true;
        self
    }

    pub fn show_header(mut self, show: bool) -> Self {
        self.show_header = show;
        self
    }

    pub fn empty(mut self, empty: impl Into<SharedString>) -> Self {
        self.empty = empty.into();
        self
    }

    /// 当前单选行（按 key，受控）。
    pub fn selected(mut self, selected: Option<SharedString>) -> Self {
        self.selected = selected;
        self
    }

    /// 显示勾选列（多选按 key，受控）。
    pub fn selectable(mut self, selectable: bool) -> Self {
        self.selectable = selectable;
        self
    }

    pub fn selected_keys(mut self, keys: Vec<SharedString>) -> Self {
        self.selected_keys = keys;
        self
    }

    pub fn on_selected_keys(
        mut self,
        listener: impl Fn(&Vec<SharedString>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_selected_keys = Some(Rc::new(listener));
        self
    }

    pub fn on_row_click(
        mut self,
        listener: impl Fn(&SharedString, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_row_click = Some(Rc::new(listener));
        self
    }

    /// 当前排序（列下标, 是否降序）受控；行排序由调用方自行完成。
    pub fn sort(mut self, sort: Option<(usize, bool)>) -> Self {
        self.sort = sort;
        self
    }

    pub fn on_sort(
        mut self,
        listener: impl Fn(&(usize, bool), &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_sort = Some(Rc::new(listener));
        self
    }

    fn column_width(&self, column: usize) -> Div {
        match self.columns.get(column).and_then(|column| column.width) {
            Some(width) => div().w(width),
            None => div().flex_1(),
        }
    }

    fn header_cell(&self, column: usize, index: usize, column_count: usize) -> Stateful<Div> {
        let definition = self.columns.get(column);
        let align = definition.map(|column| column.align).unwrap_or_default();
        let title = definition
            .map(|column| column.title.clone())
            .unwrap_or_default();
        let sortable = definition.is_some_and(|column| column.sortable);
        let mut cell = self
            .column_width(column)
            .id(ElementId::Name(
                format!("{:?}-data-header-{column}", self.id).into(),
            ))
            .flex()
            .flex_row()
            .items_center()
            .h(px(row_height()))
            .px(px(cell_padding_inline()))
            .overflow_hidden()
            .whitespace_nowrap()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(header_color())
            .child(title.clone());
        if sortable {
            let arrow = match self.sort {
                Some((sorted, desc)) if sorted == column => {
                    if desc {
                        "↓"
                    } else {
                        "↑"
                    }
                }
                _ => "↕",
            };
            cell = cell
                .gap_1()
                .cursor(CursorStyle::PointingHand)
                .child(div().text_xs().child(arrow));
            if let Some(on_sort) = self.on_sort.clone() {
                let current = self.sort;
                cell = a11y::click_void(cell, move |window, cx| {
                    on_sort(&next_sort(current, column), window, cx)
                });
            }
        }
        cell = match align {
            DataColumnAlign::Left => cell.justify_start(),
            DataColumnAlign::Center => cell.justify_center(),
            DataColumnAlign::Right => cell.justify_end(),
        };
        if column > 0 {
            cell = cell.border_l_1().border_color(border_color());
        }
        Semantics::new(Role::ColumnHeader, title)
            .id(format!("{:?}-data-header-{column}-a11y", self.id))
            .row(0, self.rows.len() + usize::from(self.show_header))
            .column(index, column_count)
            .focusable(sortable && self.on_sort.is_some())
            .apply(cell)
    }

    fn check_all_cell(&self, keys: &[SharedString], column_count: usize) -> Stateful<Div> {
        let selected_set: HashSet<&str> = self.selected_keys.iter().map(AsRef::as_ref).collect();
        let all = !keys.is_empty() && keys.iter().all(|key| selected_set.contains(key.as_ref()));
        let some = keys.iter().any(|key| selected_set.contains(key.as_ref()));
        let next = data_table_toggle_visible(&self.selected_keys, keys);
        let mut cell = div()
            .id(ElementId::Name(
                format!("{:?}-data-check-all-cell", self.id).into(),
            ))
            .w(px(selection_column_width()))
            .h(px(row_height()))
            .flex()
            .items_center()
            .justify_center()
            .cursor(CursorStyle::PointingHand)
            .child(check_box(
                &format!("{:?}-data-check-all", self.id),
                all,
                some && !all,
            ));
        if let Some(on_selected_keys) = self.on_selected_keys.clone() {
            cell = a11y::click_void(cell, move |window, cx| {
                on_selected_keys(&next, window, cx)
            });
        }
        if self.bordered {
            cell = cell.border_r_1().border_color(border_color());
        }
        Semantics::new(Role::CheckBox, "全选")
            .id(format!("{:?}-data-check-all-a11y", self.id))
            .toggled(if all {
                Toggled::True
            } else if some {
                Toggled::Mixed
            } else {
                Toggled::False
            })
            .row(0, self.rows.len() + usize::from(self.show_header))
            .column(0, column_count)
            .focusable(self.on_selected_keys.is_some())
            .apply(cell)
    }

    fn row_check_cell(
        &self,
        row: &DataRow,
        local: usize,
        column_count: usize,
    ) -> Stateful<Div> {
        let checked = self
            .selected_keys
            .iter()
            .any(|key| key == &row.key);
        let next = data_table_toggle_key(&self.selected_keys, &row.key);
        let mut cell = div()
            .id(ElementId::Name(
                format!("{:?}-data-check-{}-cell", self.id, row.key).into(),
            ))
            .w(px(selection_column_width()))
            .h(px(row_height()))
            .flex()
            .items_center()
            .justify_center()
            .cursor(CursorStyle::PointingHand)
            .child(check_box(
                &format!("{:?}-data-check-{}", self.id, row.key),
                checked,
                false,
            ));
        if let Some(on_selected_keys) = self.on_selected_keys.clone() {
            cell = a11y::click(cell, move |_, window, cx| {
                cx.stop_propagation();
                on_selected_keys(&next, window, cx);
            });
        }
        if self.bordered {
            cell = cell.border_r_1().border_color(border_color());
        }
        Semantics::new(
            Role::CheckBox,
            SharedString::from(format!("选择第 {} 行", local + 1)),
        )
        .id(format!(
            "{:?}-data-check-{}-a11y",
            self.id, row.key
        ))
        .toggled(if checked {
            Toggled::True
        } else {
            Toggled::False
        })
        .row(local + 1, self.rows.len() + usize::from(self.show_header))
        .column(0, column_count)
        .focusable(self.on_selected_keys.is_some())
        .apply(cell)
    }

    fn data_cell(
        &self,
        row: &DataRow,
        local: usize,
        column: usize,
        index: usize,
        column_count: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> Stateful<Div> {
        let definition = self.columns.get(column);
        let align = definition.map(|column| column.align).unwrap_or_default();
        let render = definition.and_then(|column| column.render.clone());
        let mut cell = self
            .column_width(column)
            .id(ElementId::Name(
                format!("{:?}-data-cell-{}-{column}", self.id, row.key).into(),
            ))
            .flex()
            .flex_row()
            .items_center()
            .h(px(row_height()))
            .px(px(cell_padding_inline()))
            .overflow_hidden();
        cell = match align {
            DataColumnAlign::Left => cell.justify_start(),
            DataColumnAlign::Center => cell.justify_center(),
            DataColumnAlign::Right => cell.justify_end(),
        };
        if column > 0 {
            cell = cell.border_l_1().border_color(border_color());
        }
        let content = match render {
            Some(render) => render(row, local, window, cx),
            None => div()
                .whitespace_nowrap()
                .child(row.text(column).to_string())
                .into_any_element(),
        };
        Semantics::new(Role::Cell, row.text(column).to_string())
            .id(format!(
                "{:?}-data-cell-{}-{column}-a11y",
                self.id, row.key
            ))
            .row(local + 1, self.rows.len() + usize::from(self.show_header))
            .column(index, column_count)
            .apply(cell.child(content))
    }

    fn row_element(
        &self,
        row: &DataRow,
        local: usize,
        keys: &[SharedString],
        active: Option<&Entity<Option<SharedString>>>,
        anchor: Option<&Entity<Option<SharedString>>>,
        focus: Option<&FocusHandle>,
        window: &mut Window,
        cx: &mut App,
    ) -> Stateful<Div> {
        let checked = self
            .selected_keys
            .iter()
            .any(|key| key == &row.key);
        let mut row_div = div()
            .id(ElementId::Name(
                format!("{:?}-data-row-{}", self.id, row.key).into(),
            ))
            .flex()
            .flex_row()
            .h(px(row_height()))
            .border_b_1()
            .border_color(border_color());
        if self.selected.as_ref() == Some(&row.key) || checked {
            row_div = row_div.bg(row_selected_bg());
        } else if self.striped && local % 2 == 1 {
            row_div = row_div.bg(header_bg());
        }
        if self.selectable {
            row_div = row_div.child(self.row_check_cell(row, local, self.columns.len() + 1));
        }
        for column in 0..self.columns.len() {
            row_div = row_div.child(self.data_cell(
                row,
                local,
                column,
                usize::from(self.selectable) + column,
                self.columns.len() + usize::from(self.selectable),
                window,
                cx,
            ));
        }

        let selectable_click = self.selectable && self.on_selected_keys.is_some();
        if selectable_click {
            if let (Some(anchor), Some(on_selected_keys)) =
                (anchor, self.on_selected_keys.clone())
            {
                let current = self.selected_keys.clone();
                let target = row.key.clone();
                let visible = keys.to_vec();
                let anchor = anchor.clone();
                let active = active.cloned();
                let focus = focus.cloned();
                row_div = row_div
                    .cursor(CursorStyle::PointingHand)
                    .hover(move |style| {
                        if checked {
                            style
                        } else {
                            style.bg(row_hover_bg())
                        }
                    });
                row_div = a11y::click(row_div, move |event, window, cx| {
                    if let Some(focus) = &focus {
                        focus.focus(window, cx);
                    }
                    if let Some(active) = &active {
                        active.update(cx, |slot, _| *slot = Some(target.clone()));
                    }
                    let modifiers = event.modifiers();
                    let previous = anchor.read(cx).clone();
                    let next = data_table_selection_after(
                        &current,
                        &visible,
                        &target,
                        previous.as_deref(),
                        modifiers.shift,
                        modifiers.control || modifiers.platform,
                    );
                    anchor.update(cx, |slot, _| *slot = Some(target.clone()));
                    on_selected_keys(&next, window, cx);
                });
            }
        } else if let Some(on_row_click) = self.on_row_click.clone() {
            let target = row.key.clone();
            let active = active.cloned();
            let focus = focus.cloned();
            row_div = row_div
                .cursor(CursorStyle::PointingHand)
                .hover(|style| style.bg(row_hover_bg()));
            row_div = a11y::click_void(row_div, move |window, cx| {
                if let Some(focus) = &focus {
                    focus.focus(window, cx);
                }
                if let Some(active) = &active {
                    active.update(cx, |slot, _| *slot = Some(target.clone()));
                }
                on_row_click(&target, window, cx);
            });
        }

        let label = row.label();
        Semantics::new(Role::Row, label)
            .id(format!("{:?}-data-row-{}-a11y", self.id, row.key))
            .row(local + 1, self.rows.len() + usize::from(self.show_header))
            .selected(self.selected.as_ref() == Some(&row.key) || checked)
            .focusable(selectable_click || self.on_row_click.is_some())
            .apply(row_div)
    }
}

impl RenderOnce for DataTable {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let this = self;
        let columns = this.columns.len();
        let table_id = format!("{:?}", this.id);
        let row_count = this.rows.len();
        let column_count = columns + usize::from(this.selectable);
        let column_offset = usize::from(this.selectable);
        let keys: Vec<SharedString> = this.rows.iter().map(|row| row.key.clone()).collect();

        #[cfg(debug_assertions)]
        {
            let duplicates = data_table_duplicate_keys(&keys);
            debug_assert!(
                duplicates.is_empty(),
                "DataTable 行 key 必须唯一：{duplicates:?}"
            );
        }

        let selection_enabled = this.selectable && this.on_selected_keys.is_some();
        let navigation_enabled = !this.rows.is_empty()
            && (this.on_row_click.is_some() || selection_enabled);
        let focus = navigation_enabled.then(|| {
            window
                .use_keyed_state(
                    ElementId::Name(format!("{table_id}-data-focus").into()),
                    cx,
                    |_, cx| cx.focus_handle(),
                )
                .read(cx)
                .clone()
        });
        let active = navigation_enabled.then(|| {
            window
                .use_keyed_state(
                    ElementId::Name(format!("{table_id}-data-active").into()),
                    cx,
                    |_, cx| cx.new(|_| None::<SharedString>),
                )
                .read(cx)
                .clone()
        });
        let anchor = selection_enabled.then(|| {
            window
                .use_keyed_state(
                    ElementId::Name(format!("{table_id}-data-anchor").into()),
                    cx,
                    |_, cx| cx.new(|_| None::<SharedString>),
                )
                .read(cx)
                .clone()
        });

        let radius = theme::with(|t| TableMetric::resolve(t).radius);
        let mut root = Semantics::new(Role::Table, "数据表格")
            .id(format!("{table_id}-data-a11y"))
            .value(SharedString::from(format!(
                "共 {row_count} 行，{column_count} 列"
            )))
            .focusable(navigation_enabled)
            .apply(
                div()
                    .id(ElementId::Name(format!("{table_id}-data-table").into()))
                    .flex()
                    .flex_col()
                    .w_full()
                    .rounded(px(radius))
                    .bg(theme::bg_container())
                    .overflow_hidden()
                    .text_sm(),
            );
        if this.bordered {
            root = root.border_1().border_color(border_color());
        }
        if let Some(focus) = &focus {
            root = root.track_focus(focus);
        }

        if row_count == 0 {
            return root.child(
                div()
                    .py_6()
                    .flex()
                    .justify_center()
                    .text_color(header_color())
                    .child(this.empty.clone()),
            );
        }

        if this.show_header {
            let mut header = div()
                .id(ElementId::Name(
                    format!("{table_id}-data-header-row").into(),
                ))
                .flex()
                .flex_row()
                .bg(header_bg())
                .border_b_1()
                .border_color(border_color());
            if this.selectable {
                header = header.child(this.check_all_cell(&keys, column_count));
            }
            for column in 0..columns {
                header = header.child(this.header_cell(
                    column,
                    column_offset + column,
                    column_count,
                ));
            }
            root = root.child(
                Semantics::new(Role::Row, "表头")
                    .id(format!("{table_id}-data-header-a11y"))
                    .row(0, row_count + 1)
                    .apply(header),
            );
        }

        for (local, row) in this.rows.iter().enumerate() {
            root = root.child(this.row_element(
                row,
                local,
                &keys,
                active.as_ref(),
                anchor.as_ref(),
                focus.as_ref(),
                window,
                cx,
            ));
        }

        if let (Some(focus), Some(active)) = (focus, active) {
            let visible = keys.clone();
            let selected_keys = this.selected_keys.clone();
            let selected = this.selected.clone();
            let on_selected_keys = this.on_selected_keys.clone();
            let on_row_click = this.on_row_click.clone();
            let anchor = anchor.clone();
            root = root.on_key_down(move |event, window, cx| {
                if !focus.is_focused(window) {
                    return;
                }
                let current = active.read(cx).clone().or_else(|| selected.clone());
                let Some(target) = data_table_navigation_target(
                    &visible,
                    current.as_deref(),
                    event.keystroke.key.as_str(),
                ) else {
                    return;
                };
                cx.stop_propagation();
                let target_key = visible[target].clone();
                active.update(cx, |slot, _| *slot = Some(target_key.clone()));
                let modifiers = event.keystroke.modifiers;
                if let (Some(on_selected_keys), Some(anchor)) =
                    (on_selected_keys.clone(), anchor.clone())
                {
                    let previous = anchor.read(cx).clone();
                    let next = data_table_selection_after(
                        &selected_keys,
                        &visible,
                        &target_key,
                        previous.as_deref(),
                        modifiers.shift,
                        modifiers.control || modifiers.platform,
                    );
                    anchor.update(cx, |slot, _| *slot = Some(target_key.clone()));
                    on_selected_keys(&next, window, cx);
                }
                if let Some(on_row_click) = &on_row_click {
                    on_row_click(&target_key, window, cx);
                }
            });
        }

        root
    }
}

#[cfg(test)]
mod tests {
    use gpui::SharedString;

    use super::{
        data_table_duplicate_keys, data_table_key_index, data_table_navigation_target,
        data_table_selection_after, data_table_toggle_key, data_table_toggle_visible,
    };

    fn keys(values: &[&str]) -> Vec<SharedString> {
        values.iter().map(|value| (*value).into()).collect()
    }

    #[test]
    fn data_table_navigation_moves_within_visible_keys() {
        let visible = keys(&["a", "b", "c"]);
        assert_eq!(data_table_navigation_target(&visible, None, "down"), Some(0));
        assert_eq!(data_table_navigation_target(&visible, None, "up"), Some(2));
        assert_eq!(
            data_table_navigation_target(&visible, Some("b"), "down"),
            Some(2)
        );
        assert_eq!(
            data_table_navigation_target(&visible, Some("b"), "up"),
            Some(0)
        );
        assert_eq!(
            data_table_navigation_target(&visible, Some("c"), "down"),
            Some(2)
        );
        assert_eq!(
            data_table_navigation_target(&visible, Some("a"), "up"),
            Some(0)
        );
        assert_eq!(
            data_table_navigation_target(&visible, Some("b"), "home"),
            Some(0)
        );
        assert_eq!(
            data_table_navigation_target(&visible, Some("b"), "end"),
            Some(2)
        );
        assert_eq!(
            data_table_navigation_target(&visible, Some("missing"), "down"),
            Some(0)
        );
        assert_eq!(
            data_table_navigation_target(&visible, Some("b"), "arrowdown"),
            Some(2)
        );
        assert_eq!(
            data_table_navigation_target(&visible, Some("b"), "left"),
            None
        );
        assert_eq!(
            data_table_navigation_target(&[], None, "down"),
            None
        );
        assert_eq!(data_table_key_index(&visible, "c"), Some(2));
    }

    #[test]
    fn data_table_toggle_tracks_keys_not_positions() {
        let selected = keys(&["a", "c"]);
        assert_eq!(
            data_table_toggle_key(&selected, "b"),
            keys(&["a", "c", "b"])
        );
        assert_eq!(
            data_table_toggle_key(&selected, "a"),
            keys(&["c"])
        );
        assert_eq!(
            data_table_toggle_key(&selected, "missing"),
            keys(&["a", "c", "missing"])
        );
    }

    #[test]
    fn data_table_toggle_visible_preserves_hidden_selection() {
        let selected = keys(&["a", "hidden"]);
        let visible = keys(&["a", "b", "c"]);
        assert_eq!(
            data_table_toggle_visible(&selected, &visible),
            keys(&["a", "hidden", "b", "c"])
        );
        let all = keys(&["a", "b", "c", "hidden"]);
        assert_eq!(
            data_table_toggle_visible(&all, &visible),
            keys(&["hidden"])
        );
        assert_eq!(
            data_table_toggle_visible(&selected, &[]),
            keys(&["a", "hidden"])
        );
    }

    #[test]
    fn data_table_selection_uses_visible_order_and_keeps_hidden_keys() {
        let visible = keys(&["a", "b", "c", "d"]);
        let selected = keys(&["a", "hidden"]);
        assert_eq!(
            data_table_selection_after(&selected, &visible, "c", Some("a"), false, false),
            keys(&["c"])
        );
        assert_eq!(
            data_table_selection_after(&selected, &visible, "c", Some("a"), true, false),
            keys(&["a", "hidden", "b", "c"])
        );
        assert_eq!(
            data_table_selection_after(&selected, &visible, "c", Some("a"), true, true),
            keys(&["a", "hidden", "b", "c"])
        );
        assert_eq!(
            data_table_selection_after(&selected, &visible, "a", None, false, true),
            keys(&["hidden"])
        );
        assert_eq!(
            data_table_selection_after(&selected, &visible, "d", Some("c"), false, true),
            keys(&["a", "hidden", "d"])
        );
        assert_eq!(
            data_table_selection_after(&selected, &visible, "missing", None, true, false),
            keys(&["a", "hidden"])
        );
    }

    #[test]
    fn data_table_reports_duplicate_keys_once_in_first_seen_order() {
        let duplicates = data_table_duplicate_keys(&keys(&[
            "a", "b", "a", "c", "b", "a",
        ]));
        assert_eq!(duplicates, keys(&["a", "b"]));
        assert!(data_table_duplicate_keys(&keys(&["a", "b", "c"])).is_empty());
    }
}
