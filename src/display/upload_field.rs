//! 统一文件入口：点击打开系统文件对话框，或直接拖入外部文件 / 目录。

use std::{path::PathBuf, rc::Rc};

use gpui::{
    App, ElementId, IntoElement, PathPromptOptions, RenderOnce, Role, SharedString, Window, div,
    prelude::*,
};

use crate::{
    a11y,
    custom::drop_zone::{DropZone, is_accepted_path},
};

/// 点击选择与 OS 拖放共用的文件入口。
///
/// ```ignore
/// UploadField::new("upload")
///     .accept(["rs", "toml"])
///     .on_accept(|paths, _, cx| { /* upload accepted paths */ })
///     .on_reject(|paths, _, cx| { /* report rejected paths */ })
/// ```
#[derive(IntoElement)]
pub struct UploadField {
    id: ElementId,
    title: SharedString,
    hint: SharedString,
    accept: Vec<SharedString>,
    height: f32,
    multiple: bool,
    directories: bool,
    disabled: bool,
    on_accept: Option<Rc<dyn Fn(&[PathBuf], &mut Window, &mut App)>>,
    on_reject: Option<Rc<dyn Fn(&[PathBuf], &mut Window, &mut App)>>,
}

impl UploadField {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            title: "点击选择或拖拽文件到此处".into(),
            hint: "支持批量选择与拖放".into(),
            accept: Vec::new(),
            height: 160.,
            multiple: true,
            directories: false,
            disabled: false,
            on_accept: None,
            on_reject: None,
        }
    }

    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = title.into();
        self
    }

    pub fn hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.hint = hint.into();
        self
    }

    /// 允许的扩展名（不带点；文件模式下空表示不限制）
    pub fn accept<I, S>(mut self, accept: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<SharedString>,
    {
        self.accept = accept.into_iter().map(Into::into).collect();
        self
    }

    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    /// 是否允许多选；关闭时对话框与拖放批次仅接受首个路径，其余进入拒绝回调
    pub fn multiple(mut self, multiple: bool) -> Self {
        self.multiple = multiple;
        self
    }

    /// 仅选择 / 接收目录；目录不参与扩展名过滤，文件将被拒绝
    pub fn directories(mut self, directories: bool) -> Self {
        self.directories = directories;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_accept(
        mut self,
        listener: impl Fn(&[PathBuf], &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_accept = Some(Rc::new(listener));
        self
    }

    pub fn on_reject(
        mut self,
        listener: impl Fn(&[PathBuf], &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_reject = Some(Rc::new(listener));
        self
    }
}

fn partition_paths(
    paths: Vec<PathBuf>,
    accept: &[SharedString],
    directories: bool,
    multiple: bool,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut accepted, mut rejected): (Vec<PathBuf>, Vec<PathBuf>) = paths
        .into_iter()
        .partition(|path| is_accepted_path(path, accept, directories));
    if !multiple && accepted.len() > 1 {
        rejected.extend(accepted.split_off(1));
    }
    (accepted, rejected)
}

impl RenderOnce for UploadField {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let disabled = self.disabled;
        let multiple = self.multiple;
        let directories = self.directories;
        let accept = self.accept.clone();
        let on_accept = self.on_accept.clone();
        let on_reject = self.on_reject.clone();
        let drop_id = ElementId::Name(format!("upload-field-{:?}-drop", self.id).into());
        let drop_zone = DropZone::new(drop_id)
            .title(self.title.clone())
            .hint(self.hint.clone())
            .accept(self.accept.clone())
            .accept_directories(directories)
            .multiple(multiple)
            .height(self.height)
            .disabled(disabled)
            .on_drop({
                let on_accept = on_accept.clone();
                move |paths, window, cx| {
                    if let Some(listener) = on_accept.as_ref() {
                        listener(paths, window, cx);
                    }
                }
            })
            .on_reject({
                let on_reject = on_reject.clone();
                move |paths, window, cx| {
                    if let Some(listener) = on_reject.as_ref() {
                        listener(paths, window, cx);
                    }
                }
            });
        let root = div().id(self.id.clone()).w_full().child(drop_zone);
        let root = a11y::Semantics::new(Role::Button, self.title)
            .id(format!("upload-field-{:?}", self.id))
            .disabled(disabled)
            .focusable(!disabled)
            .apply(root);

        if disabled {
            return root;
        }

        let options = PathPromptOptions {
            files: !directories,
            directories,
            multiple,
            prompt: Some(
                if directories {
                    "选择目录"
                } else {
                    "选择文件"
                }
                .into(),
            ),
        };
        a11y::click_void(root, move |window, cx| {
            let receiver = cx.prompt_for_paths(options.clone());
            let app = cx.to_async();
            let window_handle = window.window_handle();
            let accept = accept.clone();
            let on_accept = on_accept.clone();
            let on_reject = on_reject.clone();
            cx.foreground_executor()
                .spawn(async move {
                    let Ok(Ok(Some(paths))) = receiver.await else {
                        return;
                    };
                    let (accepted, rejected) =
                        partition_paths(paths, &accept, directories, multiple);
                    let _ = app.update(|cx| {
                        let _ = window_handle.update(cx, |_, window, cx| {
                            if let Some(listener) = on_accept.as_ref()
                                && !accepted.is_empty()
                            {
                                listener(&accepted, window, cx);
                            }
                            if let Some(listener) = on_reject.as_ref()
                                && !rejected.is_empty()
                            {
                                listener(&rejected, window, cx);
                            }
                        });
                    });
                })
                .detach();
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accept(items: &[&str]) -> Vec<SharedString> {
        items.iter().map(|item| (*item).into()).collect()
    }

    fn names(paths: &[PathBuf]) -> Vec<String> {
        paths
            .iter()
            .map(|path| path.to_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn upload_field_partitions_extensions_and_directories() {
        let directory = std::env::temp_dir();
        let (accepted, rejected) = partition_paths(
            vec![
                PathBuf::from("main.RS"),
                PathBuf::from("image.png"),
                directory.clone(),
            ],
            &accept(&["rs"]),
            true,
            true,
        );
        assert_eq!(names(&accepted), vec![directory.display().to_string()]);
        assert_eq!(
            names(&rejected),
            vec!["main.RS".to_string(), "image.png".to_string()]
        );
    }

    #[test]
    fn upload_field_directory_mode_rejects_files_without_filters() {
        let directory = std::env::temp_dir();
        let (accepted, rejected) = partition_paths(
            vec![PathBuf::from("main.rs"), directory.clone()],
            &[],
            true,
            true,
        );
        assert_eq!(names(&accepted), vec![directory.display().to_string()]);
        assert_eq!(names(&rejected), vec!["main.rs".to_string()]);
    }

    #[test]
    fn upload_field_single_mode_rejects_overflow() {
        let (accepted, rejected) = partition_paths(
            vec![PathBuf::from("a.rs"), PathBuf::from("b.toml")],
            &accept(&["rs", "toml"]),
            false,
            false,
        );
        assert_eq!(names(&accepted), vec!["a.rs"]);
        assert_eq!(names(&rejected), vec!["b.toml"]);
    }

    #[test]
    fn upload_field_fully_rejected_batch_is_preserved() {
        let (accepted, rejected) = partition_paths(
            vec![PathBuf::from("a.png"), PathBuf::from("b.jpg")],
            &accept(&["rs"]),
            false,
            true,
        );
        assert!(accepted.is_empty());
        assert_eq!(names(&rejected), vec!["a.png", "b.jpg"]);
    }
}
