//! 外部文件拖放区：接收从操作系统拖入的文件 / 文件夹，
//!
//! - 拖入悬停时整块高亮（拖拽落点高亮）
//! - 支持按扩展名或目录模式过滤，未通过的路径走 `on_reject`
//! - 禁用态不响应拖放
//!
//! gpui 会把平台的 `FileDropEvent` 翻译成携带 [`ExternalPaths`] 的内部拖拽，
//! 因此这里用普通的 `drag_over` / `can_drop` / `on_drop` 即可完成落点高亮与接收。
//!
//! ```ignore
//! DropZone::new("drop")
//!     .title("拖拽文件到此处")
//!     .hint("支持批量上传")
//!     .accept(["rs", "toml"])
//!     .on_drop(|paths, _window, cx| { /* 处理文件 */ })
//! ```

use std::{path::Path, path::PathBuf, rc::Rc};

use gpui::{
    App, ElementId, ExternalPaths, FontWeight, IntoElement, RenderOnce, Role, SharedString, Window,
    div, prelude::*, px,
};

use crate::{a11y, theme};

/// 文件拖放区
#[derive(IntoElement)]
pub struct DropZone {
    id: ElementId,
    icon: SharedString,
    title: SharedString,
    hint: SharedString,
    accept: Vec<SharedString>,
    accept_directories: bool,
    multiple: bool,
    height: f32,
    disabled: bool,
    on_drop: Option<Rc<dyn Fn(&[PathBuf], &mut Window, &mut App)>>,
    on_reject: Option<Rc<dyn Fn(&[PathBuf], &mut Window, &mut App)>>,
}

impl DropZone {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            icon: "📥".into(),
            title: "拖拽文件到此处上传".into(),
            hint: "松开鼠标即可添加".into(),
            accept: Vec::new(),
            accept_directories: false,
            multiple: true,
            height: 132.,
            disabled: false,
            on_drop: None,
            on_reject: None,
        }
    }

    /// 顶部图标（默认 📥）
    pub fn icon(mut self, icon: impl Into<SharedString>) -> Self {
        self.icon = icon.into();
        self
    }

    /// 主标题
    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = title.into();
        self
    }

    /// 副标题 / 操作提示
    pub fn hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.hint = hint.into();
        self
    }

    /// 允许的扩展名（不带点；空表示不限制）
    pub fn accept<I, S>(mut self, accept: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<SharedString>,
    {
        self.accept = accept.into_iter().map(Into::into).collect();
        self
    }

    /// 仅允许目录通过（目录不参与扩展名过滤，文件将被拒绝）
    pub fn accept_directories(mut self, accept: bool) -> Self {
        self.accept_directories = accept;
        self
    }

    /// 是否允许多个文件通过；关闭时仅接受首个文件，其余进入拒绝回调
    pub fn multiple(mut self, multiple: bool) -> Self {
        self.multiple = multiple;
        self
    }

    /// 区域高度（默认 132）
    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    /// 禁用拖放（灰色的静态区域）
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// 接收通过过滤的文件
    pub fn on_drop(
        mut self,
        listener: impl Fn(&[PathBuf], &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_drop = Some(Rc::new(listener));
        self
    }

    /// 被当前过滤规则拒绝的路径
    pub fn on_reject(
        mut self,
        listener: impl Fn(&[PathBuf], &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_reject = Some(Rc::new(listener));
        self
    }
}

/// 判断路径扩展名是否命中白名单（空名单视为全部接受）
pub fn is_accepted(path: &Path, accept: &[SharedString]) -> bool {
    if accept.is_empty() {
        return true;
    }
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    accept
        .iter()
        .any(|item| item.trim_start_matches('.').eq_ignore_ascii_case(ext))
}

pub(crate) fn is_accepted_path(
    path: &Path,
    accept: &[SharedString],
    accept_directories: bool,
) -> bool {
    if path.is_dir() {
        accept_directories
    } else {
        !accept_directories && is_accepted(path, accept)
    }
}

impl RenderOnce for DropZone {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let m = theme::with(crate::theme::metric::drop_zone_metric);
        let disabled = self.disabled;
        let mut body = div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_1()
            .px_4()
            .py_3()
            .child(
                div()
                    .text_size(px(m.icon_size))
                    .text_color(if disabled {
                        theme::text_disabled()
                    } else {
                        theme::primary()
                    })
                    .child(self.icon.clone()),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if disabled {
                        theme::text_disabled()
                    } else {
                        theme::text()
                    })
                    .child(self.title.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme::text_secondary())
                    .child(self.hint.clone()),
            );

        if !self.accept.is_empty() {
            let list = self
                .accept
                .iter()
                .map(|ext| format!(".{ext}"))
                .collect::<Vec<_>>()
                .join(" ");
            body = body.child(
                div()
                    .mt_1()
                    .text_xs()
                    .text_color(theme::text_disabled())
                    .child(format!("支持格式：{list}")),
            );
        }

        let formats = if self.accept.is_empty() {
            "支持所有文件格式".to_string()
        } else {
            format!(
                "支持格式：{}",
                self.accept
                    .iter()
                    .map(|ext| format!(".{ext}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        };
        let base = div()
            .id(self.id.clone())
            .flex()
            .items_center()
            .justify_center()
            .w_full()
            .h(px(self.height))
            .rounded_lg()
            .border_1()
            .border_dashed()
            .border_color(theme::border())
            .bg(if disabled {
                theme::bg_layout()
            } else {
                theme::bg_container()
            })
            .child(body);
        let base = a11y::Semantics::new(Role::Group, self.title.clone())
            .id(format!("drop-zone-{:?}", self.id))
            .description(format!("{}；{formats}", self.hint))
            .disabled(disabled)
            .apply(base);

        if disabled {
            return base;
        }

        let accept = self.accept.clone();
        let accept_directories = self.accept_directories;
        let multiple = self.multiple;
        let on_drop = self.on_drop.clone();
        let on_reject = self.on_reject.clone();

        base.hover(|style| style.border_color(theme::primary_hover()))
            .drag_over::<ExternalPaths>(|style, _paths, _window, _cx| {
                // 拖入悬停：整块高亮（落点反馈）
                style.bg(theme::primary_bg()).border_color(theme::primary())
            })
            .can_drop(|value, _window, _cx| value.downcast_ref::<ExternalPaths>().is_some())
            .on_drop::<ExternalPaths>(move |paths, window, cx| {
                let (mut accepted, mut rejected): (Vec<PathBuf>, Vec<PathBuf>) = paths
                    .paths()
                    .iter()
                    .cloned()
                    .partition(|path| is_accepted_path(path, &accept, accept_directories));
                if !multiple && accepted.len() > 1 {
                    rejected.extend(accepted.split_off(1));
                }
                if !accepted.is_empty()
                    && let Some(listener) = on_drop.as_ref()
                {
                    listener(&accepted, window, cx);
                }
                if !rejected.is_empty()
                    && let Some(listener) = on_reject.as_ref()
                {
                    listener(&rejected, window, cx);
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accept(items: &[&str]) -> Vec<SharedString> {
        items.iter().map(|item| (*item).into()).collect()
    }

    fn partition(paths: &[&str], accept: &[SharedString]) -> (Vec<String>, Vec<String>) {
        let (accepted, rejected): (Vec<PathBuf>, Vec<PathBuf>) = paths
            .iter()
            .map(|path| PathBuf::from(*path))
            .partition(|path| is_accepted(path, accept));
        (
            accepted
                .iter()
                .map(|path| path.to_str().unwrap().to_string())
                .collect(),
            rejected
                .iter()
                .map(|path| path.to_str().unwrap().to_string())
                .collect(),
        )
    }

    #[test]
    fn extension_filter_is_case_insensitive_and_accepts_dotted_items() {
        let accept = accept(&[".RS", "toml"]);
        assert!(is_accepted(Path::new("main.rs"), &accept));
        assert!(is_accepted(Path::new("CONFIG.TOML"), &accept));
        assert!(!is_accepted(Path::new("image.png"), &accept));
        assert!(!is_accepted(Path::new("LICENSE"), &accept));
    }

    #[test]
    fn empty_accept_list_accepts_every_path() {
        assert!(is_accepted(Path::new("image.png"), &[]));
        assert!(is_accepted(Path::new("LICENSE"), &[]));
    }

    #[test]
    fn directories_bypass_extension_filter_only_when_enabled() {
        let directory = std::env::temp_dir();
        let accept = accept(&["rs"]);
        assert!(!is_accepted_path(&directory, &accept, false));
        assert!(is_accepted_path(&directory, &accept, true));
        assert!(is_accepted_path(Path::new("main.rs"), &accept, false));
        assert!(!is_accepted_path(Path::new("main.rs"), &accept, true));
        assert!(!is_accepted_path(Path::new("main.rs"), &[], true));
    }

    #[test]
    fn fully_rejected_batch_reaches_reject_partition() {
        assert_eq!(
            partition(&["a.png", "b.jpg"], &accept(&["rs", "toml"])),
            (vec![], vec!["a.png".to_string(), "b.jpg".to_string()])
        );
    }

    #[test]
    fn mixed_batch_preserves_order_in_both_partitions() {
        assert_eq!(
            partition(
                &["a.png", "main.RS", "b.jpg", "config.toml"],
                &accept(&["rs", "toml"]),
            ),
            (
                vec!["main.RS".to_string(), "config.toml".to_string()],
                vec!["a.png".to_string(), "b.jpg".to_string()]
            )
        );
    }
}
