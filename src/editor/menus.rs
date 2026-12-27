use std::collections::HashMap;
use std::io::Cursor;
use std::ops::Range;
use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, ClipboardItem, Context, CursorStyle, Image, ImageFormat, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, Point, SharedString, Window, div, prelude::*, px, svg,
};

use crate::markdown::{BlockType, InlineKind, LineDecoration, raw_wiki_link_ranges};

use super::shortcut::{ShortcutRenderStyle, render_shortcut};
use super::*;

#[derive(Clone, PartialEq, Eq)]
pub(super) enum WorkspaceMenuAction {
    Settings,
    Help,
    AddLocal,
    AddSsh,
    NewFile,
    NewFolder,
    Sort(SidebarSortMode),
    FileListDisplay(FileListDisplayMode),
    Terminal(ChatAgentCli),
    TerminalCommand(String, TerminalMenuCommand),
    Image {
        pane: PaneId,
        tab: Option<String>,
        path: Option<PathBuf>,
        generation: u64,
        reveal: bool,
    },
    SplitTab(String, PaneId, SplitDirection),
    MoveTab(String, PaneId, usize),
    RemoteCreate {
        parent: moeka_fs::path::ResourcePath,
        generation: u64,
        folder: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TerminalMenuCommand {
    Copy,
    Paste,
    SelectAll,
    Clear,
}

#[derive(Clone)]
enum MenuItemBehavior {
    DismissExport,
    PreserveExport,
    Workspace(usize),
    Resource(ResourceMenuEntry),
    ResourceExport(usize),
    Tab(TabMenuAction),
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum TabMenuAction {
    Close,
    CloseOthers,
    CloseLeft,
    CloseRight,
    CloseSaved,
    Pin(bool),
    Split(PaneId, SplitDirection),
    Move(PaneId),
    Chat(moeka_fs::path::ResourcePath, u64),
    Export(Option<moeka_fs::path::ResourcePath>, u64),
    RevealTree(moeka_fs::path::ResourcePath, u64),
    RevealNative(PathBuf),
    CopyPath(moeka_fs::path::ResourcePath, bool),
}

impl TabMenuAction {
    fn pane_target(&self) -> Option<(PaneId, Option<SplitDirection>)> {
        match self {
            Self::Split(pane, direction) => Some((*pane, Some(*direction))),
            Self::Move(pane) => Some((*pane, None)),
            _ => None,
        }
    }
}

struct TabMenuRow {
    action: Option<TabMenuAction>,
    label: String,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ResourceMenuEntry {
    action: file_tree::ResourceMenuAction,
    resource: moeka_fs::path::ResourcePath,
    paths: Vec<moeka_fs::path::ResourcePath>,
    is_dir: bool,
    generation: u64,
    starred: bool,
    clipboard: Option<(Vec<moeka_fs::path::ResourcePath>, bool)>,
    starred_workspace: Option<workspace_strip::WorkspaceKey>,
}

struct ResourceMenuRow {
    entry: Option<ResourceMenuEntry>,
    label: String,
}

#[derive(Clone, Copy)]
struct ExportMenuOption {
    label: &'static str,
    icon: &'static str,
    format: export::ExportFormat,
    target: export::ExportTarget,
}

fn export_menu_options() -> Vec<ExportMenuOption> {
    let formats = [
        (
            "Markdown",
            "assets/icons/menu/markdown.svg",
            export::ExportFormat::Markdown,
        ),
        (
            "HTML",
            "assets/icons/menu/html.svg",
            export::ExportFormat::Html,
        ),
        (
            "PDF",
            "assets/icons/menu/pdf.svg",
            export::ExportFormat::Pdf,
        ),
        (
            "PNG",
            "assets/icons/menu/png.svg",
            export::ExportFormat::Png,
        ),
    ];
    [export::ExportTarget::File, export::ExportTarget::Clipboard]
        .into_iter()
        .flat_map(|target| {
            formats
                .into_iter()
                .map(move |(label, icon, format)| ExportMenuOption {
                    label,
                    icon,
                    format,
                    target,
                })
        })
        .collect()
}

fn workspace_menu_actions(
    kind: &ContextMenuKind,
    editor: &EditorView,
) -> Option<Vec<WorkspaceMenuAction>> {
    let mut actions = match kind {
        ContextMenuKind::SidebarSettings => vec![
            WorkspaceMenuAction::Settings,
            WorkspaceMenuAction::Help,
            WorkspaceMenuAction::AddLocal,
        ],
        ContextMenuKind::AddWorkspace => vec![WorkspaceMenuAction::AddLocal],
        ContextMenuKind::SidebarCreate => vec![
            WorkspaceMenuAction::NewFile,
            WorkspaceMenuAction::NewFolder,
            WorkspaceMenuAction::AddLocal,
        ],
        ContextMenuKind::RemoteCreate { parent, generation } => {
            let mut actions = [false, true]
                .into_iter()
                .map(|folder| WorkspaceMenuAction::RemoteCreate {
                    parent: parent.clone(),
                    generation: *generation,
                    folder,
                })
                .collect::<Vec<_>>();
            actions.push(WorkspaceMenuAction::AddLocal);
            actions
        }
        ContextMenuKind::TerminalTabCreate => {
            let mut agent_clis = ChatAgentCli::all();
            agent_clis.sort_by_key(|agent_cli| !matches!(agent_cli, ChatAgentCli::Terminal));
            return Some(
                agent_clis
                    .into_iter()
                    .map(WorkspaceMenuAction::Terminal)
                    .collect(),
            );
        }
        ContextMenuKind::Terminal { tab_id } => {
            let mut actions = [
                TerminalMenuCommand::Copy,
                TerminalMenuCommand::Paste,
                TerminalMenuCommand::SelectAll,
                TerminalMenuCommand::Clear,
            ]
            .into_iter()
            .map(|command| WorkspaceMenuAction::TerminalCommand(tab_id.clone(), command))
            .collect::<Vec<_>>();
            if let Some(source) = editor.pane_id_for_tab(tab_id) {
                actions.extend(
                    [
                        SplitDirection::Left,
                        SplitDirection::Right,
                        SplitDirection::Up,
                        SplitDirection::Down,
                    ]
                    .into_iter()
                    .map(|direction| {
                        WorkspaceMenuAction::SplitTab(tab_id.clone(), source, direction)
                    }),
                );
                actions.extend(
                    editor
                        .pane_layout
                        .leaf_ids()
                        .into_iter()
                        .enumerate()
                        .filter(|(_, pane)| *pane != source)
                        .map(|(index, pane)| {
                            WorkspaceMenuAction::MoveTab(tab_id.clone(), pane, index)
                        }),
                );
            }
            return Some(actions);
        }
        ContextMenuKind::Image {
            pane_id,
            tab_id,
            path,
            generation,
        } => {
            return Some(
                [false, true]
                    .into_iter()
                    .map(|reveal| WorkspaceMenuAction::Image {
                        pane: *pane_id,
                        tab: tab_id.clone(),
                        path: path.clone(),
                        generation: *generation,
                        reveal,
                    })
                    .collect(),
            );
        }
        ContextMenuKind::SidebarSort { file_list } => {
            let mut actions = vec![
                WorkspaceMenuAction::Sort(SidebarSortMode::CreatedDesc),
                WorkspaceMenuAction::Sort(SidebarSortMode::CreatedAsc),
                WorkspaceMenuAction::Sort(SidebarSortMode::NameAsc),
                WorkspaceMenuAction::Sort(SidebarSortMode::NameDesc),
            ];
            if *file_list {
                actions.extend([
                    WorkspaceMenuAction::FileListDisplay(FileListDisplayMode::Title),
                    WorkspaceMenuAction::FileListDisplay(FileListDisplayMode::FileName),
                ]);
            }
            return Some(actions);
        }
        _ => return None,
    };
    if crate::platform::capabilities::CHILD_PROCESSES {
        actions.push(WorkspaceMenuAction::AddSsh);
    }
    Some(actions)
}

impl WorkspaceMenuAction {
    fn pane_target(&self) -> Option<(PaneId, Option<SplitDirection>)> {
        match self {
            Self::SplitTab(_, pane, direction) => Some((*pane, Some(*direction))),
            Self::MoveTab(_, pane, _) => Some((*pane, None)),
            _ => None,
        }
    }

    fn label(&self, editor: &EditorView) -> String {
        match self {
            Self::Settings => editor.t(crate::i18n::TextKey::SettingsTitle).to_owned(),
            Self::Help => editor.t(crate::i18n::TextKey::HelpManual).to_owned(),
            Self::AddLocal => crate::i18n::remote_text(editor.ui_language, "add_local_directory"),
            Self::AddSsh => crate::i18n::remote_text(editor.ui_language, "add_ssh_directory"),
            Self::NewFile => editor.t(crate::i18n::TextKey::NewFile).to_owned(),
            Self::NewFolder => editor.t(crate::i18n::TextKey::MenuNewFolder).to_owned(),
            Self::Sort(mode) => editor.t(mode.label_key()).to_owned(),
            Self::FileListDisplay(mode) => editor.t(mode.label_key()).to_owned(),
            Self::Terminal(cli) => cli.localized_label(editor.ui_language).to_owned(),
            Self::TerminalCommand(_, command) => editor
                .t(match command {
                    TerminalMenuCommand::Copy => crate::i18n::TextKey::Copy,
                    TerminalMenuCommand::Paste => crate::i18n::TextKey::Paste,
                    TerminalMenuCommand::SelectAll => crate::i18n::TextKey::SelectAll,
                    TerminalMenuCommand::Clear => crate::i18n::TextKey::ClearTerminal,
                })
                .to_owned(),
            Self::Image { reveal, .. } => editor
                .t(if *reveal {
                    crate::i18n::TextKey::RevealInFinder
                } else {
                    crate::i18n::TextKey::Copy
                })
                .to_owned(),
            Self::SplitTab(_, _, direction) => editor
                .t(match direction {
                    SplitDirection::Left => crate::i18n::TextKey::SplitTabLeft,
                    SplitDirection::Right => crate::i18n::TextKey::SplitTabRight,
                    SplitDirection::Up => crate::i18n::TextKey::SplitTabUp,
                    SplitDirection::Down => crate::i18n::TextKey::SplitTabDown,
                })
                .to_owned(),
            Self::MoveTab(_, _, index) => {
                crate::i18n::move_tab_to_pane_label(editor.ui_language, index + 1)
            }
            Self::RemoteCreate { folder, .. } => editor
                .t(if *folder {
                    crate::i18n::TextKey::MenuNewFolder
                } else {
                    crate::i18n::TextKey::NewFile
                })
                .to_owned(),
        }
    }

    fn icon(&self) -> Option<&'static str> {
        match self {
            Self::Settings => Some("assets/icons/appearance/setting.svg"),
            Self::Help => Some(DOC_SVG_PATH),
            Self::AddLocal => Some("assets/icons/menu/new-folder.svg"),
            Self::AddSsh => Some("assets/icons/menu/terminal.svg"),
            Self::NewFile => Some(MENU_NEW_FILE_SVG_PATH),
            Self::NewFolder => Some(MENU_NEW_FOLDER_SVG_PATH),
            Self::Sort(_) | Self::FileListDisplay(_) => None,
            Self::Terminal(cli) => Some(cli.icon_path()),
            Self::TerminalCommand(..) | Self::SplitTab(..) | Self::MoveTab(..) => None,
            Self::Image { reveal: false, .. } => Some(MENU_COPY_SVG_PATH),
            Self::Image { reveal: true, .. } => Some(MENU_LOCATE_SVG_PATH),
            Self::RemoteCreate { folder: true, .. } => Some(MENU_NEW_FOLDER_SVG_PATH),
            Self::RemoteCreate { folder: false, .. } => Some(MENU_NEW_FILE_SVG_PATH),
        }
    }

    fn checked(&self, editor: &EditorView) -> bool {
        match self {
            Self::Sort(mode) => editor.sidebar_sort_mode == *mode,
            Self::FileListDisplay(mode) => editor.file_list_display_mode == *mode,
            _ => false,
        }
    }

    fn activate(&self, editor: &mut EditorView, window: &mut Window, cx: &mut Context<EditorView>) {
        match self {
            Self::Settings => editor.open_settings_tab(cx),
            Self::Help => editor.open_welcome_tab(cx),
            Self::AddLocal => editor.pick_workspace_folder(cx),
            Self::AddSsh => editor.on_connect_ssh(&crate::actions::ConnectSsh, window, cx),
            Self::NewFile => editor.start_create_file(editor.sidebar_root.clone(), window, cx),
            Self::NewFolder => editor.start_create_dir(editor.sidebar_root.clone(), window, cx),
            Self::Sort(mode) => {
                editor.sidebar_sort_mode = *mode;
                editor.app_settings.set_sidebar_sort_mode(*mode);
                editor.app_settings.save();
                if editor.workspace_search_visible {
                    editor.clear_workspace_search_preview_state();
                    editor.sort_workspace_search_results();
                    editor.workspace_search_scroll_handle.scroll_to_item(0);
                    editor.workspace_search_render_limit =
                        super::list_viewport::SEARCH_LIST_POLICY.initial_count;
                }
                editor.invalidate_sidebar_items_cache();
                editor.context_menu = None;
                cx.notify();
            }
            Self::FileListDisplay(mode) => {
                editor.file_list_display_mode = *mode;
                editor.app_settings.set_file_list_display_mode(*mode);
                editor.app_settings.save();
                editor.context_menu = None;
                cx.notify();
            }
            Self::RemoteCreate {
                parent,
                generation,
                folder,
            } => {
                if editor.remote_generation == *generation {
                    editor.start_remote_sidebar_create(parent.clone(), *folder, window, cx);
                }
            }
            Self::Terminal(cli) => {
                editor.create_terminal_tab(*cli, cx);
            }
            Self::TerminalCommand(id, command) => match command {
                TerminalMenuCommand::Copy => {
                    let _ = editor.copy_chat_terminal_selection(id, cx);
                }
                TerminalMenuCommand::Paste => editor.paste_chat_terminal_from_clipboard(id, cx),
                TerminalMenuCommand::SelectAll => {
                    let _ = editor.select_all_chat_terminal(id, cx);
                }
                TerminalMenuCommand::Clear => editor.clear_terminal(id, cx),
            },
            Self::Image {
                pane,
                tab,
                path,
                generation,
                reveal,
            } => {
                if editor.current_pane_id() != *pane
                    || &editor.active_tab_id != tab
                    || &editor.current_file_path != path
                    || editor.remote_generation != *generation
                    || !editor.active_tab_is_image()
                {
                    editor.notify_error(editor.t(crate::i18n::TextKey::Unavailable).to_owned(), cx);
                } else if *reveal {
                    if let Some(path) = path {
                        editor.reveal_in_file_manager(path, cx);
                    }
                } else {
                    editor.copy_active_image_to_clipboard(cx);
                }
            }
            Self::SplitTab(id, source, direction) => {
                if editor.pane_id_for_tab(id) == Some(*source) {
                    editor.split_pane_with_tab(*source, *direction, id, cx);
                } else {
                    editor.notify_error(editor.t(crate::i18n::TextKey::Unavailable).to_owned(), cx);
                }
            }
            Self::MoveTab(id, target, _) => {
                if editor
                    .pane_id_for_tab(id)
                    .is_some_and(|source| source != *target)
                    && editor.pane_layout.leaf_ids().contains(target)
                {
                    editor.move_tab_to_pane(id, *target, None, cx);
                } else {
                    editor.notify_error(editor.t(crate::i18n::TextKey::Unavailable).to_owned(), cx);
                }
            }
        }
    }
}

// Menu construction must not probe mounts just to decide which actions to show.
fn lexical_menu_image_path(
    raw: &str,
    file_dir: Option<&Path>,
    root: Option<&Path>,
) -> Option<PathBuf> {
    if raw.is_empty() || helpers::is_remote_image_url(raw) {
        return None;
    }
    if crate::platform::paths::is_file_url(raw) {
        return crate::platform::paths::path_from_file_url(raw);
    }
    let decoded = percent_encoding::percent_decode_str(raw).decode_utf8_lossy();
    let path = crate::platform::paths::expand_tilde(&decoded)?;
    Some(if path.is_absolute() {
        path
    } else if let Some(base) = file_dir.or(root) {
        base.join(path)
    } else {
        path
    })
}

#[cfg(test)]
mod filesystem_free_menu_tests {
    use super::lexical_menu_image_path;
    use std::path::{Path, PathBuf};

    #[cfg(feature = "gpui-test-support")]
    #[gpui::test]
    fn workspace_sort_menu_omits_file_list_display_modes(cx: &mut gpui::TestAppContext) {
        use super::*;
        use gpui::{AppContext, Render, Subscription};

        struct Harness(gpui::Entity<EditorView>, Subscription);
        impl Render for Harness {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let _ = &self.1;
                self.0.update(cx, |editor, cx| {
                    div()
                        .size_full()
                        .child(editor.render_context_menu(window, cx))
                })
            }
        }

        let editor = cx.update(|cx| {
            cx.new(|cx| {
                let mut editor = EditorView::new_with_mode(cx, true, false, Some("draft"), false);
                editor.ui_language = UiLanguage::English;
                editor.styles.ui.spec.animations_enabled = false;
                editor.last_window_height = 1200.0;
                editor.last_window_width = 1000.0;
                editor
            })
        });
        let (_, cx) = cx.add_window_view(|_, cx| {
            Harness(editor.clone(), cx.observe(&editor, |_, _, cx| cx.notify()))
        });
        cx.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor.open_sidebar_sort_menu(gpui::point(px(100.0), px(100.0)), cx);
            })
        });
        assert!(cx.debug_bounds("menu-item-Name (A-Z)").is_some());
        assert!(cx.debug_bounds("menu-item-Show Title").is_none());
        assert!(cx.debug_bounds("menu-item-Show File Name").is_none());
        cx.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor.open_file_list_sort_menu(gpui::point(px(100.0), px(100.0)), cx);
            })
        });
        assert!(cx.debug_bounds("menu-item-Name (A-Z)").is_some());
        assert!(cx.debug_bounds("menu-item-Show Title").is_some());
        assert!(cx.debug_bounds("menu-item-Show File Name").is_some());
    }

    #[cfg(feature = "gpui-test-support")]
    #[gpui::test]
    fn tab_resource_menu_order_and_copy_are_shared_for_local_and_ssh(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::*;
        use gpui::{AppContext, Render, Subscription};
        use moeka_fs::path::{FilesystemId, NativePath, ResourcePath};
        struct Harness(gpui::Entity<EditorView>, Subscription);
        impl Render for Harness {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let _ = &self.1;
                self.0.update(cx, |editor, cx| {
                    div()
                        .size_full()
                        .child(editor.render_context_menu(window, cx))
                })
            }
        }
        let editor = cx.update(|cx| {
            cx.new(|cx| {
                let mut editor = EditorView::new_with_mode(cx, true, false, Some("draft"), false);
                editor.ui_language = UiLanguage::English;
                editor.styles.ui.spec.animations_enabled = false;
                editor.last_window_height = 1200.0;
                editor.last_window_width = 1000.0;
                editor
            })
        });
        let directory = tempfile::tempdir().unwrap();
        let local = directory.path().join("note.md");
        let remote_root = ResourcePath {
            filesystem: FilesystemId::Ssh([7; 32]),
            path: NativePath::unix_absolute("/workspace").unwrap(),
        };
        let remote_path = remote_root.join_child("note.md").unwrap();
        for remote in [false, true] {
            let (_, cx) = cx.add_window_view(|_, cx| {
                Harness(editor.clone(), cx.observe(&editor, |_, _, cx| cx.notify()))
            });
            cx.update(|_, cx| {
                editor.update(cx, |editor, cx| {
                    let tab = &mut editor.tabs[0];
                    tab.path = (!remote).then(|| local.clone());
                    tab.is_remote = remote;
                    tab.remote = remote.then(|| config_store::RemoteTabState {
                        peer_scope: None,
                        destination: "example.invalid".into(),
                        config_file: None,
                        root: remote_root.clone(),
                        resource: Some(remote_path.clone()),
                        revision: None,
                        save_uncertain: false,
                        pending_resource: None,
                        line_ending_crlf: false,
                    });
                    let id = tab.id.clone();
                    editor.open_context_menu(
                        ContextMenu {
                            position: gpui::point(px(0.0), px(0.0)),
                            kind: ContextMenuKind::Tab { tab_id: id },
                        },
                        false,
                        cx,
                    );
                })
            });
            cx.run_until_parked();
            let labels = [
                crate::i18n::add_file_to_chat_label(UiLanguage::English),
                crate::i18n::translate(UiLanguage::English, crate::i18n::TextKey::RevealInFileTree),
                crate::i18n::translate(UiLanguage::English, crate::i18n::TextKey::CopyRelativePath),
                crate::i18n::translate(UiLanguage::English, crate::i18n::TextKey::CopyPath),
            ];
            let bounds = labels.map(|label| {
                cx.debug_bounds(Box::leak(format!("menu-item-{label}").into_boxed_str()))
                    .expect(label)
            });
            for pair in bounds.windows(2) {
                assert!(pair[0].top() < pair[1].top());
            }
            let reveal = Box::leak(
                format!(
                    "menu-item-{}",
                    crate::i18n::translate(
                        UiLanguage::English,
                        crate::i18n::TextKey::RevealInFinder
                    )
                )
                .into_boxed_str(),
            );
            assert_eq!(cx.debug_bounds(reveal).is_some(), !remote);
            cx.simulate_click(bounds[3].center(), Default::default());
            cx.update(|_, cx| {
                assert_eq!(
                    cx.read_from_clipboard().unwrap().text().unwrap(),
                    if remote {
                        "/workspace/note.md".into()
                    } else {
                        local.display().to_string()
                    }
                );
            });
        }
    }

    #[cfg(feature = "gpui-test-support")]
    #[gpui::test]
    fn export_submenu_has_eight_rows_and_reserves_their_height(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        let editor = cx.update(|cx| {
            cx.new(|cx| super::EditorView::new_with_mode(cx, true, false, Some("draft"), false))
        });
        editor.update(cx, |editor, cx| {
            let path = moeka_fs::path::ResourcePath::local(Path::new("unavailable/note.md"));
            let rows = editor.render_export_context_submenu(
                &super::ExportMenuSource::Resource(path.clone()),
                cx,
            );
            assert_eq!(rows.len(), 8);
            assert_eq!(
                editor.format_submenu_height(&super::ContextMenuKind::Export {
                    source: super::ExportMenuSource::Resource(path),
                }),
                editor.scaled(editor.styles.context_menu.menu_padding_y_px) * 2.0
                    + editor.scaled(editor.styles.context_menu.menu_item_height_px) * 10.0,
            );
        });
    }

    #[cfg(feature = "gpui-test-support")]
    #[gpui::test]
    fn unsaved_and_outside_workspace_tabs_offer_all_exports(cx: &mut gpui::TestAppContext) {
        use super::*;
        use crate::editor::{commands::ExtraCommand, shortcut::CommandId};
        use gpui::{AppContext, Render, Subscription};

        struct Harness(gpui::Entity<EditorView>, Subscription);
        impl Render for Harness {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let _ = &self.1;
                self.0.update(cx, |editor, cx| {
                    div()
                        .size_full()
                        .child(editor.render_context_menu(window, cx))
                })
            }
        }

        let editor = cx.update(|cx| {
            cx.new(|cx| {
                let mut editor = EditorView::new_with_mode(cx, true, false, Some("draft"), false);
                editor.ui_language = UiLanguage::English;
                editor.styles.ui.spec.animations_enabled = false;
                editor.workspaces.clear();
                editor.sidebar_root = PathBuf::new();
                editor.last_window_width = 1000.0;
                editor.last_window_height = 800.0;
                editor
            })
        });
        let (_, cx) = cx.add_window_view(|_, cx| {
            Harness(editor.clone(), cx.observe(&editor, |_, _, cx| cx.notify()))
        });
        for path in [None, Some(PathBuf::from("/outside/note.txt"))] {
            cx.update(|_, cx| {
                editor.update(cx, |editor, cx| {
                    editor.tabs[0].path = path.clone();
                    let tab_id = editor.tabs[0].id.clone();
                    editor.open_context_menu(
                        ContextMenu {
                            position: gpui::point(px(100.0), px(100.0)),
                            kind: ContextMenuKind::Tab {
                                tab_id: tab_id.clone(),
                            },
                        },
                        false,
                        cx,
                    );
                    editor.context_submenu = Some(ContextMenuKind::Export {
                        source: ExportMenuSource::Tab(tab_id),
                    });
                    for command in [
                        ExtraCommand::ExportMarkdown,
                        ExtraCommand::ExportHtml,
                        ExtraCommand::ExportPdf,
                        ExtraCommand::ExportPng,
                    ] {
                        assert!(editor.command_state(CommandId::Extra(command)).enabled);
                    }
                })
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds("export-menu-trigger").is_some());
            for label in ["Markdown", "HTML", "PDF", "PNG"] {
                assert!(
                    cx.debug_bounds(Box::leak(format!("menu-item-{label}").into_boxed_str()))
                        .is_some(),
                    "missing {label} export for {path:?}"
                );
            }
        }
    }

    #[test]
    fn image_paths_are_lexical_even_when_the_mount_is_unavailable() {
        let base = Path::new("unavailable-image-mount");
        assert_eq!(
            lexical_menu_image_path("images/missing%20image.png", Some(base), None),
            Some(base.join("images/missing image.png"))
        );
        assert_eq!(
            lexical_menu_image_path("missing.png", None, Some(base)),
            Some(base.join("missing.png"))
        );
        assert_eq!(
            lexical_menu_image_path("missing.png", None, None),
            Some(PathBuf::from("missing.png"))
        );
    }

    #[test]
    fn remote_images_do_not_become_local_menu_paths() {
        assert!(lexical_menu_image_path("https://example.test/image.png", None, None).is_none());
        assert!(lexical_menu_image_path("", None, None).is_none());
    }

    #[test]
    fn file_urls_are_decoded_without_probing_the_target() {
        let expected =
            crate::platform::paths::path_from_file_url("file:///unavailable/image%20one.png");
        assert_eq!(
            lexical_menu_image_path("file:///unavailable/image%20one.png", None, None),
            expected
        );
    }
}

fn wrapped_menu_anchor(
    wrapped: &WrappedLine,
    position: Point<Pixels>,
    line_height: f32,
    content_x: f32,
    text_top: f32,
) -> Point<Pixels> {
    let row = wrapped.row_for_y(position.y, px(line_height));
    gpui::point(
        px(content_x) + position.x,
        px(text_top)
            + wrapped.row_top(row, px(line_height))
            + wrapped.row_height(row, px(line_height)),
    )
}

#[cfg(test)]
#[test]
fn input_menu_anchors_follow_actual_row_bottoms() {
    let wrapped = super::input_wrap::test_wrapped_line(&[24.0, 60.0, 24.0]);
    let tall_row = wrapped_menu_anchor(
        &wrapped,
        gpui::point(px(10.0), px(24.0)),
        24.0,
        100.0,
        200.0,
    );
    assert_eq!(tall_row, gpui::point(px(110.0), px(284.0)));
    let following_row =
        wrapped_menu_anchor(&wrapped, gpui::point(px(8.0), px(84.0)), 24.0, 100.0, 200.0);
    assert_eq!(following_row, gpui::point(px(108.0), px(308.0)));
    let uniform = super::input_wrap::test_wrapped_line(&[]);
    assert_eq!(
        wrapped_menu_anchor(&uniform, gpui::point(px(8.0), px(48.0)), 24.0, 100.0, 200.0),
        gpui::point(px(108.0), px(272.0))
    );
}

fn current_raw_wiki_link_range(
    decoration: Option<&LineDecoration>,
    line_content: &str,
    cursor_col: usize,
    selection_start_col: usize,
    selection_end_col: usize,
) -> Option<Range<usize>> {
    raw_wiki_link_ranges(line_content, decoration)
        .into_iter()
        .find(|range| {
            let cursor_in_range = cursor_col >= range.start && cursor_col <= range.end;
            let selection_in_range =
                selection_start_col >= range.start && selection_end_col <= range.end;
            cursor_in_range || selection_in_range
        })
}

fn menu_icon_column_metrics(icon_size_px: f32, check_size_px: f32, gap_px: f32) -> (f32, f32) {
    (check_size_px.max(icon_size_px), gap_px)
}

fn front_matter_type_label_key(ty: front_matter::FrontMatterType) -> &'static str {
    use front_matter::FrontMatterType::*;
    match ty {
        Text => "text",
        MultilineText => "multiline_text",
        Checkbox => "checkbox",
        Date => "date",
        DateTime => "date_time",
        List => "list",
        Number => "number",
        Empty => "empty",
        Object => "object",
        Raw => "raw",
    }
}

fn front_matter_type_menu_matches(
    current_pane: PaneId,
    current_tab: Option<&str>,
    current_source: &str,
    pane: PaneId,
    tab: Option<&str>,
    source: &str,
) -> bool {
    current_pane == pane && current_tab == tab && current_source == source
}

fn front_matter_type_choice_enabled(
    current: Option<front_matter::FrontMatterType>,
    target: front_matter::FrontMatterType,
    read_only: bool,
    can_convert: impl FnOnce() -> bool,
) -> bool {
    current.is_some()
        && target != front_matter::FrontMatterType::Raw
        && !read_only
        // The planner validates the property span and may reset incompatible values.
        && (current == Some(target) || can_convert())
}

// Global icon tooltips are suppressed while menus are open. Menu explanations
// use GPUI's item tooltip instead, with the same theme and wrapping behavior.
struct FrontMatterTypeMenuTooltip {
    editor: gpui::Entity<EditorView>,
    text: SharedString,
}

impl gpui::Render for FrontMatterTypeMenuTooltip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let editor = self.editor.read(cx);
        let styles = &editor.styles.tooltip;
        let font_size = editor.scaled(styles.tooltip_title_font_size_px);
        let surface = editor.styles.tooltip_surface();
        crate::ui::surface::surface(&surface, editor.ui_scale)
            .max_w(px(editor.scaled(styles.tooltip_max_width_px)))
            .px(px(editor.scaled(styles.tooltip_padding_x_px)))
            .py(px(editor.scaled(styles.tooltip_padding_y_px)))
            .font_family(SharedString::from(editor.styles.ui_font_family))
            .text_size(px(font_size))
            .line_height(px(
                font_size * editor.styles.ui.spec.tooltip_line_height_factor
            ))
            .text_color(styles.tooltip_title_text_color)
            .child(tooltip::render_tooltip_text(
                editor,
                window,
                &self.text,
                false,
                editor.scaled(
                    styles.tooltip_max_width_px
                        - styles.tooltip_padding_x_px * 2.0
                        - styles.tooltip_border_width_px * 2.0,
                ),
            ))
    }
}

#[derive(Clone, Copy)]
struct ContextMenuPanelLayout {
    left: f32,
    estimated_top: f32,
    max_height: f32,
    bottom_anchor: Option<f32>,
    overlay_width: f32,
    overlay_height: f32,
    margin: f32,
}

#[derive(Clone, Copy)]
enum FormatMenuHoverBehavior {
    None,
    ClearSubmenu,
}

type MenuHandler = Rc<dyn Fn(&mut EditorView, &mut Window, &mut Context<EditorView>)>;

#[derive(Clone)]
enum GenericMenuAction {
    Activate(MenuHandler),
    Submenu(ContextMenuKind),
}

#[derive(Clone)]
struct GenericMenuEntry {
    action: GenericMenuAction,
    row: usize,
}

#[derive(Clone)]
struct GenericMenuOrigin {
    pane: PaneId,
    tab: Option<String>,
    path: Option<PathBuf>,
    source: Arc<str>,
    selection: Range<usize>,
    line: Option<usize>,
    cells: Option<table_handles::TableCellSelection>,
    border: Option<table_handles::TableBorderSelection>,
    generation: u64,
}

impl GenericMenuOrigin {
    fn matches(&self, editor: &EditorView) -> bool {
        self.pane == editor.current_pane_id()
            && self.tab == editor.active_tab_id
            && self.path == editor.current_file_path
            && self.source.as_ref() == editor.buffer.text()
            && self.selection == editor.cursor.selection_range()
            && self.line == editor.line_format_toolbar_line
            && self.cells == editor.table_cell_selection
            && self.border == editor.table_handles.selection
            && self.generation == editor.remote_generation
    }
}

#[derive(Default)]
pub(super) struct GenericMenuState {
    origin: Option<GenericMenuOrigin>,
    main: RefCell<Vec<GenericMenuEntry>>,
    submenu: RefCell<Vec<GenericMenuEntry>>,
    rendering_submenu: Cell<bool>,
    main_row: Cell<usize>,
    submenu_row: Cell<usize>,
    main_scroll: ScrollHandle,
    submenu_scroll: ScrollHandle,
    selected: Option<usize>,
    submenu_selected: Option<usize>,
    keyboard_navigation: bool,
}

struct SlashMenuItem {
    label: String,
    filter_text: &'static str,
    icon: Option<&'static str>,
    shortcut: Option<SharedString>,
    action: FormatMenuAction,
}

#[derive(Default)]
pub(crate) struct SelectionToolbarMenuHover {
    regions: HashMap<&'static str, gpui::Hitbox>,
    open_region: Option<&'static str>,
    open_epoch: usize,
    open_task: Option<Task<()>>,
    close_task: Option<Task<()>>,
}

#[derive(Default)]
pub(crate) struct TableAdjustmentMenu {
    popup_table: Option<usize>,
    bounds: Cell<Option<Bounds<Pixels>>>,
}

struct SelectionToolbarHoverRegion {
    child: AnyElement,
    editor: gpui::Entity<EditorView>,
    region: &'static str,
    menu_kind: Option<ContextMenuKind>,
}

impl IntoElement for SelectionToolbarHoverRegion {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl gpui::Element for SelectionToolbarHoverRegion {
    type RequestLayoutState = ();
    type PrepaintState = gpui::Hitbox;

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> (gpui::LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> gpui::Hitbox {
        self.child.prepaint(window, cx);
        if self.region == "table-adjustment-menu" {
            self.editor
                .read(cx)
                .table_adjustment_menu
                .bounds
                .set(Some(bounds));
        }
        window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        hitbox: &mut gpui::Hitbox,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) {
        self.child.paint(window, cx);
        let editor = self.editor.clone();
        let region = self.region;
        let menu_kind = self.menu_kind.clone();
        let hitbox = hitbox.clone();
        window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
            if phase != gpui::DispatchPhase::Capture {
                return;
            }
            let hovered = hitbox.is_hovered(window) && !cx.has_active_drag();
            editor.update(cx, |this, cx| {
                if this.format_toolbar_menu_origin.is_some()
                    || this.generic_menu.keyboard_navigation
                {
                    this.cancel_selection_toolbar_menu_open(region);
                    return;
                }
                if hovered && let Some(kind) = &menu_kind {
                    if let ContextMenuKind::TableResize { table_start_line } = kind
                        && region == "table-cells-trigger"
                    {
                        if this.table_adjustment_menu.popup_table != Some(*table_start_line) {
                            this.table_adjustment_menu.popup_table = Some(*table_start_line);
                            this.table_size_hover = None;
                            cx.notify();
                        }
                    } else if matches!(kind, ContextMenuKind::FormatHeading)
                        && region != "inline-heading-trigger"
                    {
                        this.schedule_selection_toolbar_menu(region, kind.clone(), bounds, cx);
                    } else {
                        this.cancel_selection_toolbar_menu_open(region);
                        this.open_selection_toolbar_menu(kind.clone(), Some(bounds), cx);
                    }
                } else if !hovered {
                    this.cancel_selection_toolbar_menu_open(region);
                }
                this.update_selection_toolbar_menu_hover(region, hovered, &hitbox, window, cx);
            });
        });
    }
}

#[derive(Clone, PartialEq)]
enum FormatToolbarEntry {
    MoreMenu,
    Action {
        action: FormatMenuAction,
        icon: &'static str,
        shortcut: Option<SharedString>,
    },
}

impl FormatToolbarEntry {
    fn menu_kind(&self) -> Option<ContextMenuKind> {
        match self {
            Self::MoreMenu => Some(ContextMenuKind::FormatMore),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
struct FormatToolbarMetrics {
    button: f32,
    gap: f32,
    padding: f32,
    border: f32,
}

impl FormatToolbarMetrics {
    fn width(self, entries: &[FormatToolbarEntry]) -> f32 {
        let content = entries.len() as f32 * self.button;
        content
            + entries.len().saturating_sub(1) as f32 * self.gap
            + 2.0 * (self.padding + self.border)
    }
}

fn format_toolbar_layout(metrics: FormatToolbarMetrics) -> ([Vec<FormatToolbarEntry>; 2], f32) {
    use FormatToolbarEntry::MoreMenu;

    let hint = crate::editor::shortcut::hint;
    let action = |action, icon, shortcut: Option<SharedString>| FormatToolbarEntry::Action {
        action,
        icon,
        shortcut,
    };
    let first_row = vec![
        action(
            FormatMenuAction::Heading1,
            HEADING_1_SVG_PATH,
            Some(hint("secondary-1")),
        ),
        action(
            FormatMenuAction::Heading2,
            HEADING_2_SVG_PATH,
            Some(hint("secondary-2")),
        ),
        action(
            FormatMenuAction::Heading3,
            HEADING_3_SVG_PATH,
            Some(hint("secondary-3")),
        ),
        action(
            FormatMenuAction::Heading4,
            HEADING_4_SVG_PATH,
            Some(hint("secondary-4")),
        ),
        action(
            FormatMenuAction::Heading5,
            HEADING_5_SVG_PATH,
            Some(hint("secondary-5")),
        ),
        action(
            FormatMenuAction::Heading6,
            HEADING_6_SVG_PATH,
            Some(hint("secondary-6")),
        ),
        action(
            FormatMenuAction::Paragraph,
            FMT_PARAGRAPH_SVG,
            Some(hint("secondary-0")),
        ),
    ];
    let second_row = vec![
        action(
            FormatMenuAction::Todo,
            FMT_TODO_SVG,
            Some(hint("secondary-alt-enter")),
        ),
        action(
            FormatMenuAction::UnorderedList,
            FMT_LIST_SVG,
            Some(hint("secondary-alt-u")),
        ),
        action(
            FormatMenuAction::OrderedList,
            FMT_ORDER_LIST_SVG,
            Some(hint("secondary-alt-o")),
        ),
        action(
            FormatMenuAction::Quote,
            FMT_QUOTE_SVG,
            Some(hint("secondary-alt-q")),
        ),
        action(
            FormatMenuAction::CodeBlock,
            FMT_CODE_SVG,
            Some(hint("secondary-alt-c")),
        ),
        action(
            FormatMenuAction::Table,
            FMT_TABLE_SVG,
            Some(hint("secondary-alt-t")),
        ),
        MoreMenu,
    ];
    let width = metrics.width(&first_row);
    ([first_row, second_row], width)
}

fn inline_format_toolbar_actions() -> Vec<(FormatMenuAction, &'static str, Option<SharedString>)> {
    let hint = crate::editor::shortcut::hint;
    vec![
        (
            FormatMenuAction::Bold,
            FMT_BOLD_SVG,
            Some(hint("secondary-b")),
        ),
        (
            FormatMenuAction::Italic,
            FMT_ITALIC_SVG,
            Some(hint("secondary-i")),
        ),
        (
            FormatMenuAction::Underline,
            FMT_UNDERLINE_SVG,
            Some(hint("secondary-u")),
        ),
        (
            FormatMenuAction::Strikethrough,
            FMT_STRIKETHROUGH_SVG,
            Some(hint("secondary-shift-x")),
        ),
        (
            FormatMenuAction::InlineCode,
            FMT_INLINE_CODE_SVG,
            Some(hint("secondary-e")),
        ),
        (
            FormatMenuAction::Highlight,
            FMT_HIGHLIGHT_SVG,
            Some("==text==".into()),
        ),
        (
            FormatMenuAction::Link,
            FMT_LINK_SVG,
            Some(hint("secondary-k")),
        ),
    ]
}

fn inline_turn_into_sections() -> [Vec<(FormatMenuAction, &'static str)>; 2] {
    [
        vec![
            (FormatMenuAction::Paragraph, FMT_PARAGRAPH_SVG),
            (FormatMenuAction::Heading1, HEADING_1_SVG_PATH),
            (FormatMenuAction::Heading2, HEADING_2_SVG_PATH),
            (FormatMenuAction::Heading3, HEADING_3_SVG_PATH),
            (FormatMenuAction::Heading4, HEADING_4_SVG_PATH),
            (FormatMenuAction::Heading5, HEADING_5_SVG_PATH),
            (FormatMenuAction::Heading6, HEADING_6_SVG_PATH),
        ],
        vec![
            (FormatMenuAction::Todo, FMT_TODO_SVG),
            (FormatMenuAction::UnorderedList, FMT_LIST_SVG),
            (FormatMenuAction::OrderedList, FMT_ORDER_LIST_SVG),
            (FormatMenuAction::Quote, FMT_QUOTE_SVG),
            (FormatMenuAction::CodeBlock, FMT_CODE_SVG),
            (FormatMenuAction::CalloutTip, FMT_CALLOUT_TIP_SVG),
        ],
    ]
}

fn inline_format_more_sections() -> [Vec<(FormatMenuAction, &'static str, Option<SharedString>)>; 2]
{
    let hint = crate::editor::shortcut::hint;
    [
        vec![
            (
                FormatMenuAction::Superscript,
                FMT_SUPERSCRIPT_SVG,
                Some("^text^".into()),
            ),
            (
                FormatMenuAction::Subscript,
                FMT_SUBSCRIPT_SVG,
                Some("~text~".into()),
            ),
            (
                FormatMenuAction::Footnote,
                FMT_FOOTNOTE_SVG,
                Some("[^note]".into()),
            ),
        ],
        vec![
            (
                FormatMenuAction::WikiLink,
                FMT_WIKI_LINK_SVG,
                Some("[[".into()),
            ),
            (FormatMenuAction::Image, FMT_IMAGE_SVG, None),
            (
                FormatMenuAction::Table,
                FMT_TABLE_SVG,
                Some(hint("secondary-alt-t")),
            ),
            (FormatMenuAction::HorizontalRule, FMT_SPLIT_SVG, None),
            (FormatMenuAction::DateTime, FMT_DATE_TIME_SVG, None),
        ],
    ]
}

fn format_action_icon(action: FormatMenuAction) -> &'static str {
    match action {
        FormatMenuAction::Heading1 => HEADING_1_SVG_PATH,
        FormatMenuAction::Heading2 => HEADING_2_SVG_PATH,
        FormatMenuAction::Heading3 => HEADING_3_SVG_PATH,
        FormatMenuAction::Heading4 => HEADING_4_SVG_PATH,
        FormatMenuAction::Heading5 => HEADING_5_SVG_PATH,
        FormatMenuAction::Heading6 => HEADING_6_SVG_PATH,
        FormatMenuAction::Quote => FMT_QUOTE_SVG,
        FormatMenuAction::UnorderedList => FMT_LIST_SVG,
        FormatMenuAction::OrderedList => FMT_ORDER_LIST_SVG,
        FormatMenuAction::Todo => FMT_TODO_SVG,
        FormatMenuAction::CodeBlock => FMT_CODE_SVG,
        FormatMenuAction::HorizontalRule => FMT_SPLIT_SVG,
        FormatMenuAction::Table => FMT_TABLE_SVG,
        _ => FMT_PARAGRAPH_SVG,
    }
}

fn aligned_submenu_top(
    trigger_top: f32,
    trigger_bottom: f32,
    submenu_height: f32,
    overlay_height: f32,
    margin: f32,
) -> f32 {
    let desired = if overlay_height - margin - trigger_top >= submenu_height {
        trigger_top
    } else if trigger_bottom - margin >= submenu_height {
        trigger_bottom - submenu_height
    } else {
        trigger_top
    };
    desired.clamp(
        margin,
        (overlay_height - margin - submenu_height).max(margin),
    )
}

fn context_more_actions() -> [(FormatMenuAction, &'static str, Option<SharedString>); 7] {
    let hint = crate::editor::shortcut::hint;
    [
        (
            FormatMenuAction::UnorderedList,
            FMT_LIST_SVG,
            Some(hint("secondary-alt-u")),
        ),
        (
            FormatMenuAction::OrderedList,
            FMT_ORDER_LIST_SVG,
            Some(hint("secondary-alt-o")),
        ),
        (FormatMenuAction::Image, FMT_IMAGE_SVG, None),
        (
            FormatMenuAction::Table,
            FMT_TABLE_SVG,
            Some(hint("secondary-alt-t")),
        ),
        (
            FormatMenuAction::CodeBlock,
            FMT_CODE_SVG,
            Some(hint("secondary-alt-c")),
        ),
        (
            FormatMenuAction::Quote,
            FMT_QUOTE_SVG,
            Some(hint("secondary-alt-q")),
        ),
        (FormatMenuAction::HorizontalRule, FMT_SPLIT_SVG, None),
    ]
}

fn format_more_actions(
    toolbar: bool,
) -> Vec<(FormatMenuAction, &'static str, Option<SharedString>)> {
    let mut actions = if toolbar {
        vec![(FormatMenuAction::HorizontalRule, FMT_SPLIT_SVG, None)]
    } else {
        context_more_actions().into_iter().collect()
    };
    actions.extend([
        (
            FormatMenuAction::WikiLink,
            FMT_WIKI_LINK_SVG,
            Some("[[".into()),
        ),
        (
            FormatMenuAction::Superscript,
            FMT_SUPERSCRIPT_SVG,
            Some("^text^".into()),
        ),
        (
            FormatMenuAction::Subscript,
            FMT_SUBSCRIPT_SVG,
            Some("~text~".into()),
        ),
        (
            FormatMenuAction::Footnote,
            FMT_FOOTNOTE_SVG,
            Some("[^note]".into()),
        ),
        (FormatMenuAction::DateTime, FMT_DATE_TIME_SVG, None),
        (
            FormatMenuAction::CalloutTip,
            FMT_CALLOUT_TIP_SVG,
            Some("> [!TIP]".into()),
        ),
        (
            FormatMenuAction::Highlight,
            FMT_HIGHLIGHT_SVG,
            Some("==text==".into()),
        ),
    ]);
    actions
}

fn inline_toolbar_submenu_layout(
    toolbar_left: f32,
    toolbar_top: f32,
    toolbar_width: f32,
    toolbar_height: f32,
    menu_width: f32,
    estimated_menu_height: f32,
    overlay_width: f32,
    overlay_height: f32,
    gap: f32,
    margin: f32,
    align_right: bool,
    min_height: f32,
) -> ContextMenuPanelLayout {
    let desired_left = if align_right {
        toolbar_left + toolbar_width - menu_width
    } else {
        toolbar_left
    };
    let left = desired_left.clamp(margin, (overlay_width - margin - menu_width).max(margin));
    let toolbar_bottom = toolbar_top + toolbar_height;
    let space_below = overlay_height - margin - (toolbar_bottom + gap);
    let space_above = toolbar_top - gap - margin;
    let (estimated_top, bottom_anchor, max_height) =
        if space_below >= estimated_menu_height || space_below >= space_above {
            (
                (toolbar_bottom + gap).max(margin),
                None,
                space_below.max(min_height),
            )
        } else {
            (
                0.0,
                Some((overlay_height - (toolbar_top - gap)).max(0.0)),
                space_above.max(min_height),
            )
        };
    ContextMenuPanelLayout {
        left,
        estimated_top,
        max_height,
        bottom_anchor,
        overlay_width,
        overlay_height,
        margin,
    }
}

fn toolbar_side_menu_position(
    toolbar_left: f32,
    toolbar_top: f32,
    toolbar_width: f32,
    toolbar_height: f32,
    menu_width: f32,
    menu_height: f32,
    overlay_width: f32,
    overlay_height: f32,
    gap: f32,
    margin: f32,
    align_bottom: bool,
) -> (f32, f32) {
    let toolbar_right = toolbar_left + toolbar_width;
    let right = toolbar_right + gap;
    let left = toolbar_left - gap - menu_width;
    let space_right = overlay_width - margin - right;
    let space_left = toolbar_left - gap - margin;
    let x = if space_right >= menu_width || space_right >= space_left {
        right
    } else {
        left
    }
    .clamp(margin, (overlay_width - margin - menu_width).max(margin));
    let desired_y = if align_bottom {
        toolbar_top + toolbar_height - menu_height
    } else {
        toolbar_top
    };
    let y = desired_y.clamp(margin, (overlay_height - margin - menu_height).max(margin));
    (x, y)
}

fn image_markdown_ranges(line_content: &str) -> Option<(Range<usize>, Range<usize>, Range<usize>)> {
    let full_start = line_content.find("![")?;
    let desc_start = full_start + 2;
    let desc_end = desc_start + line_content[desc_start..].find("](")?;
    let url_start = desc_end + 2;
    let url_end = url_start + line_content[url_start..].find(')')?;
    Some((
        full_start..url_end + 1,
        desc_start..desc_end,
        url_start..url_end,
    ))
}

fn table_cells_popup_layout(
    parent: Bounds<Pixels>,
    overlay: ContextMenuPanelLayout,
    width: f32,
    gap: f32,
) -> ContextMenuPanelLayout {
    let (left, top) = toolbar_side_menu_position(
        parent.left().into(),
        parent.top().into(),
        parent.size.width.into(),
        parent.size.height.into(),
        width,
        0.0,
        overlay.overlay_width,
        overlay.overlay_height,
        gap,
        overlay.margin,
        false,
    );
    ContextMenuPanelLayout {
        left,
        estimated_top: top,
        bottom_anchor: None,
        max_height: (overlay.overlay_height - top - overlay.margin).max(1.0),
        ..overlay
    }
}

/// Innermost `[desc](url)` containing `col`, skipping image syntax (`![`).
fn markdown_link_ranges(
    line_content: &str,
    col: usize,
) -> Option<(Range<usize>, Range<usize>, Range<usize>)> {
    let bytes = line_content.as_bytes();
    let mut search_from = 0;
    while let Some(offset) = line_content[search_from..].find('[') {
        let full_start = search_from + offset;
        search_from = full_start + 1;
        if full_start > 0 && bytes[full_start - 1] == b'!' {
            continue;
        }
        let desc_start = full_start + 1;
        let Some(desc_len) = line_content[desc_start..].find("](") else {
            continue;
        };
        let desc_end = desc_start + desc_len;
        let url_start = desc_end + 2;
        let Some(url_len) = line_content[url_start..].find(')') else {
            continue;
        };
        let url_end = url_start + url_len;
        if (full_start..=url_end + 1).contains(&col) {
            return Some((
                full_start..url_end + 1,
                desc_start..desc_end,
                url_start..url_end,
            ));
        }
    }
    None
}

#[derive(Clone)]
pub(super) struct ImageMenuTarget {
    pub(super) line: usize,
    pub(super) full_range: Range<usize>,
    pub(super) desc_range: Range<usize>,
    pub(super) url_range: Range<usize>,
}

const TABLE_CONTEXT_MENU_WIDTH_PX: f32 = 188.0;

#[derive(Clone, Copy)]
struct TableMenuLayout {
    rows: bool,
    columns: bool,
    alignment: bool,
    paste_insert: bool,
    clear: bool,
}

impl TableMenuLayout {
    fn new(is_front_matter: bool) -> Self {
        Self {
            rows: true,
            columns: !is_front_matter,
            alignment: !is_front_matter,
            paste_insert: !is_front_matter,
            clear: true,
        }
    }

    fn counts(self) -> (usize, usize) {
        let has_structure_actions = self.rows || self.columns;
        let items = 3 * self.alignment as usize
            + 3 * self.rows as usize
            + 3 * self.columns as usize
            + 1 // Delete Table / Front Matter
            + 3 // Copy, Cut, Paste Overwrite
            + self.paste_insert as usize
            + self.clear as usize;
        let separators = self.alignment as usize
            + 2 * has_structure_actions as usize
            + 1 // Structure / clipboard
            + self.clear as usize;
        (items, separators)
    }
}

struct TableMenuSelection {
    table: usize,
    rows: Vec<usize>,
    columns: Vec<usize>,
    first_row: usize,
    last_row: usize,
    first_column: usize,
    last_column: usize,
    is_front_matter: bool,
    border_axis: Option<bool>,
}

impl TableMenuSelection {
    fn for_border(
        table: usize,
        is_column: bool,
        index: usize,
        border: Option<&super::table_handles::TableBorderSelection>,
        is_front_matter: bool,
    ) -> Self {
        let (first, last) = border
            .and_then(|selection| selection.insertion_edges())
            .unwrap_or((index, index));
        let indices = border
            .map(|selection| selection.indices.clone())
            .unwrap_or_else(|| vec![index]);
        if is_column {
            Self {
                table,
                rows: vec![0],
                columns: indices,
                first_row: 0,
                last_row: 0,
                first_column: first,
                last_column: last,
                is_front_matter,
                border_axis: Some(true),
            }
        } else {
            Self {
                table,
                rows: indices,
                columns: vec![0],
                first_row: first,
                last_row: last,
                first_column: 0,
                last_column: 0,
                is_front_matter,
                border_axis: Some(false),
            }
        }
    }
}

impl EditorView {
    pub(super) fn install_context_menu_key_priority(&mut self, cx: &mut Context<Self>) {
        if self.context_menu_key_subscription.is_some() {
            return;
        }
        let editor = cx.entity().downgrade();
        self.context_menu_key_subscription =
            Some(cx.intercept_keystrokes(move |event, window, cx| {
                let Some(editor) = editor.upgrade() else {
                    return;
                };
                if editor.read(cx).presentation_window != Some(window.window_handle())
                    || !editor.read(cx).context_menu_takes_focus()
                {
                    return;
                }
                let event = gpui::KeyDownEvent {
                    keystroke: event.keystroke.clone(),
                    is_held: false,
                };
                editor.update(cx, |this, cx| {
                    use crate::ui::interaction::{MenuKey, menu_key};
                    window.suppress_key_release(&event.keystroke);
                    if !matches!(menu_key(&event), MenuKey::Modified) {
                        let handlers = [
                            Self::on_workspace_menu_key_down,
                            Self::on_tab_menu_key_down,
                            Self::on_pdf_menu_key_down,
                            Self::on_resource_menu_key_down,
                            Self::on_front_matter_menu_key_down,
                            Self::on_toolbar_format_menu_key_down,
                            Self::on_context_menu_priority_key_down,
                        ];
                        for handler in handlers {
                            handler(this, &event, window, cx);
                            if window.default_prevented() {
                                break;
                            }
                        }
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                });
            }));
    }

    pub(super) fn context_menu_takes_focus(&self) -> bool {
        self.dialog.is_none()
            && self.context_menu_opacity_target > 0.0
            && self.context_menu.as_ref().is_some_and(|menu| {
                !matches!(menu.kind, ContextMenuKind::WikiLink)
                    && !(matches!(menu.kind, ContextMenuKind::Format)
                        && self.slash_menu_start.is_some())
            })
    }

    fn generic_menu_active(&self) -> bool {
        self.context_menu_takes_focus()
            && self.context_menu.as_ref().is_some_and(|menu| {
                matches!(
                    menu.kind,
                    ContextMenuKind::Format
                        | ContextMenuKind::FormatHeading
                        | ContextMenuKind::FormatMore
                        | ContextMenuKind::Table { .. }
                        | ContextMenuKind::TableBorder { .. }
                )
            })
    }

    fn register_generic_menu_item(
        &self,
        item: AnyElement,
        action: GenericMenuAction,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.generic_menu_active() {
            return item;
        }
        let submenu = self.generic_menu.rendering_submenu.get();
        let entries = if submenu {
            &self.generic_menu.submenu
        } else {
            &self.generic_menu.main
        };
        let index = entries.borrow().len();
        let row = if submenu {
            &self.generic_menu.submenu_row
        } else {
            &self.generic_menu.main_row
        };
        entries.borrow_mut().push(GenericMenuEntry {
            action,
            row: row.get(),
        });
        row.set(row.get() + 1);
        let selected = if submenu {
            self.generic_menu.submenu_selected
        } else {
            self.generic_menu.selected
        };
        let background = self
            .styles
            .menu_item(false)
            .control
            .resolve(crate::style::ControlState {
                selected: true,
                ..Default::default()
            })
            .background;
        div()
            .id(SharedString::from(format!(
                "menu-keyboard-{submenu}-{index}"
            )))
            .w_full()
            .when(selected == Some(index), |item| item.bg(background))
            .on_hover(cx.listener(move |this, hovered, _, cx| {
                if *hovered {
                    let selected = if submenu {
                        &mut this.generic_menu.submenu_selected
                    } else {
                        &mut this.generic_menu.selected
                    };
                    if *selected != Some(index) {
                        *selected = Some(index);
                        cx.notify();
                    }
                }
            }))
            .child(item)
            .into_any_element()
    }

    pub(super) fn on_context_menu_priority_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::ui::interaction::{MenuKey, menu_key};
        if !self.context_menu_takes_focus() {
            return;
        }
        self.generic_menu.keyboard_navigation = true;
        let key = menu_key(event);
        if matches!(key, MenuKey::Escape) {
            if self.context_submenu.take().is_some() {
                self.generic_menu.submenu_selected = None;
                self.resource_export_selected = None;
                self.context_submenu_hovered = false;
                self.context_submenu_aim = None;
                cx.notify();
            } else {
                self.close_context_menu(cx);
            }
        } else if let Some(ContextMenuKind::TableResize { table_start_line }) =
            self.context_menu.as_ref().map(|menu| menu.kind.clone())
        {
            let current_size = self
                .table_lines_for_block(table_start_line)
                .map(|(_, _, lines)| {
                    let model = crate::table_ops::parse_table_block(&lines);
                    (model.data_rows.len().max(1), model.col_count.max(1))
                });
            let (mut rows, mut columns) = self.table_size_hover.or(current_size).unwrap_or((1, 1));
            let max_rows = crate::table_ops::TABLE_SIZE_PICKER_MAX_ROWS;
            let max_columns = crate::table_ops::TABLE_SIZE_PICKER_MAX_COLUMNS;
            rows = rows.clamp(1, max_rows);
            columns = columns.clamp(1, max_columns);
            match event.keystroke.key.as_str() {
                "up" => rows = rows.saturating_sub(1).max(1),
                "down" => rows = (rows + 1).min(max_rows),
                "left" => columns = columns.saturating_sub(1).max(1),
                "right" => columns = (columns + 1).min(max_columns),
                "home" => (rows, columns) = (1, 1),
                "end" => (rows, columns) = (max_rows, max_columns),
                "enter" | "space" => {
                    if self.generic_menu_source_current() && !self.active_tab_is_read_only() {
                        window.focus(&self.focus_handle);
                        self.table_resize(table_start_line, rows, columns, cx);
                    } else {
                        self.close_context_menu(cx);
                        self.notify_error(self.t(crate::i18n::TextKey::Unavailable).to_owned(), cx);
                    }
                }
                "tab" => self.close_context_menu(cx),
                _ => {}
            }
            if self.context_menu.is_some() {
                self.table_size_hover = Some((rows, columns));
                cx.notify();
            }
        } else if self.generic_menu_active() {
            let submenu = self.context_submenu.is_some();
            let entries = if submenu {
                self.generic_menu.submenu.borrow().clone()
            } else {
                self.generic_menu.main.borrow().clone()
            };
            match key {
                MenuKey::Move(direction) => {
                    let indices: Vec<_> = (0..entries.len()).collect();
                    let selected = if submenu {
                        &mut self.generic_menu.submenu_selected
                    } else {
                        &mut self.generic_menu.selected
                    };
                    *selected =
                        crate::ui::interaction::menu_selection(&indices, *selected, direction);
                    if let Some(entry) = selected.and_then(|index| entries.get(index)) {
                        let scroll = if submenu {
                            &self.generic_menu.submenu_scroll
                        } else {
                            &self.generic_menu.main_scroll
                        };
                        scroll.scroll_to_item(self.context_menu_scroll_index(entry.row));
                    }
                    cx.notify();
                }
                MenuKey::CloseSubmenu if submenu => {
                    self.context_submenu = None;
                    self.context_submenu_aim = None;
                    self.context_submenu_hovered = false;
                    self.generic_menu.submenu_selected = None;
                    cx.notify();
                }
                MenuKey::Activate | MenuKey::OpenSubmenu => {
                    let selected = if submenu {
                        self.generic_menu.submenu_selected
                    } else {
                        self.generic_menu.selected
                    };
                    if let Some(entry) = selected.and_then(|index| entries.get(index)).cloned() {
                        if !self.generic_menu_source_current() {
                            self.close_context_menu(cx);
                            self.notify_error(
                                self.t(crate::i18n::TextKey::Unavailable).to_owned(),
                                cx,
                            );
                        } else {
                            match entry.action {
                                GenericMenuAction::Submenu(kind) => {
                                    self.context_submenu = Some(kind);
                                    self.context_submenu_aim = None;
                                    self.context_submenu_hovered = false;
                                    self.generic_menu.submenu_selected = None;
                                    cx.notify();
                                }
                                GenericMenuAction::Activate(handler)
                                    if matches!(key, MenuKey::Activate) =>
                                {
                                    window.focus(&self.focus_handle);
                                    handler(self, window, cx);
                                }
                                _ => {}
                            }
                        }
                    }
                }
                MenuKey::Tab => self.close_context_menu(cx),
                _ => {}
            }
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn generic_menu_source_current(&self) -> bool {
        self.generic_menu
            .origin
            .as_ref()
            .is_some_and(|origin| origin.matches(self))
    }

    fn shared_menu_handler(
        &self,
        handler: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> MenuHandler {
        let origin = self
            .generic_menu_active()
            .then(|| self.generic_menu.origin.clone())
            .flatten();
        Rc::new(move |this, window, cx| {
            if origin.as_ref().is_some_and(|origin| !origin.matches(this)) {
                this.close_context_menu(cx);
                this.notify_error(this.t(crate::i18n::TextKey::Unavailable).to_owned(), cx);
                return;
            }
            handler(this, window, cx);
        })
    }

    fn restore_context_menu_focus_later(&self, cx: &mut Context<Self>) {
        let Some(window) = self.presentation_window else {
            return;
        };
        let editor = cx.entity().downgrade();
        cx.defer(move |cx| {
            let Some(editor) = editor.upgrade() else {
                return;
            };
            if editor.read(cx).context_menu_takes_focus()
                || editor.read(cx).dialog.is_some()
                || !cx
                    .windows()
                    .iter()
                    .any(|open| open.window_id() == window.window_id())
            {
                return;
            }
            if let Err(error) = window.update(cx, |_, window, cx| {
                editor.update(cx, |editor, _| editor.context_menu_focus.leave(window));
            }) {
                eprintln!("Failed to restore context menu focus: {error:#}");
            }
        });
    }

    fn front_matter_menu_current(
        &self,
        kind: &ContextMenuKind,
    ) -> Option<(usize, front_matter::FrontMatterType)> {
        let ContextMenuKind::FrontMatterType {
            line,
            pane_id,
            tab_id,
            source,
        } = kind
        else {
            return None;
        };
        if !front_matter_type_menu_matches(
            self.current_pane_id(),
            self.active_tab_id.as_deref(),
            self.buffer.text(),
            *pane_id,
            tab_id.as_deref(),
            source,
        ) {
            return None;
        }
        front_matter::property_type(&self.buffer, &self.decorations, *line)
            .map(|current| (*line, current))
    }

    fn front_matter_menu_choice_enabled(
        &self,
        kind: &ContextMenuKind,
        target: front_matter::FrontMatterType,
    ) -> bool {
        let current = self.front_matter_menu_current(kind);
        front_matter_type_choice_enabled(
            current.map(|(_, ty)| ty),
            target,
            self.active_tab_is_read_only(),
            || {
                current.is_some_and(|(line, _)| {
                    front_matter::type_change_edit(&self.buffer, &self.decorations, line, target)
                        .is_some()
                })
            },
        )
    }

    fn activate_front_matter_menu_choice(
        &mut self,
        kind: &ContextMenuKind,
        target: front_matter::FrontMatterType,
        cx: &mut Context<Self>,
    ) {
        if !self.front_matter_menu_choice_enabled(kind, target) {
            self.notify_error(self.t(crate::i18n::TextKey::Unavailable).to_string(), cx);
            return;
        }
        let Some((line, current)) = self.front_matter_menu_current(kind) else {
            return;
        };
        self.close_context_menu(cx);
        if current != target {
            self.change_front_matter_type(line, target, cx);
        }
    }

    pub(super) fn on_front_matter_menu_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::ui::interaction::{MenuKey, menu_key};

        if self.dialog.is_some() {
            return;
        }
        let Some(kind @ ContextMenuKind::FrontMatterType { .. }) =
            self.context_menu.as_ref().map(|menu| menu.kind.clone())
        else {
            return;
        };
        let key = menu_key(event);
        if matches!(key, MenuKey::Modified) {
            self.close_context_menu(cx);
            return;
        }
        if matches!(key, MenuKey::Escape) {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        if self.context_menu_opacity_target == 0.0 {
            return;
        }
        match key {
            MenuKey::Move(direction) => {
                let indices: Vec<_> = front_matter::TYPES
                    .iter()
                    .enumerate()
                    .filter_map(|(index, target)| {
                        self.front_matter_menu_choice_enabled(&kind, *target)
                            .then_some(index)
                    })
                    .collect();
                self.workspace_menu_selected = crate::ui::interaction::menu_selection(
                    &indices,
                    self.workspace_menu_selected,
                    direction,
                );
                if let Some(index) = self.workspace_menu_selected {
                    self.workspace_menu_scroll
                        .scroll_to_item(self.context_menu_scroll_index(index));
                }
                cx.notify();
            }
            MenuKey::Activate => {
                if let Some(target) = self
                    .workspace_menu_selected
                    .and_then(|index| front_matter::TYPES.get(index).copied())
                {
                    self.activate_front_matter_menu_choice(&kind, target, cx);
                }
            }
            MenuKey::Tab => self.close_context_menu(cx),
            _ => {}
        }
    }

    fn activate_toolbar_format_action(&mut self, action: FormatMenuAction, cx: &mut Context<Self>) {
        if self
            .format_toolbar_menu_origin
            .as_ref()
            .is_some_and(|(pane, tab, source, line)| {
                *pane != self.current_pane_id()
                    || *tab != self.active_tab_id
                    || source != self.buffer.text()
                    || self.line_format_toolbar_line != Some(*line)
                    || self.active_tab_is_read_only()
            })
        {
            self.close_context_menu(cx);
            self.notify_error(self.t(crate::i18n::TextKey::Unavailable).to_owned(), cx);
            return;
        }
        self.execute_format_menu_action(action, cx);
    }

    pub(super) fn on_toolbar_format_menu_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::ui::interaction::{MenuKey, menu_key};
        if self.dialog.is_some()
            || self.format_toolbar_menu_origin.is_none()
            || !self
                .context_menu
                .as_ref()
                .is_some_and(|menu| matches!(menu.kind, ContextMenuKind::FormatMore))
        {
            return;
        }
        let key = menu_key(event);
        if matches!(key, MenuKey::Escape) {
            return;
        }
        if matches!(key, MenuKey::Modified) {
            self.close_context_menu(cx);
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        if self.context_menu_opacity_target == 0.0 {
            return;
        }
        let actions = format_more_actions(true);
        match key {
            MenuKey::Move(direction) => {
                let indices: Vec<_> = (0..actions.len()).collect();
                self.workspace_menu_selected = crate::ui::interaction::menu_selection(
                    &indices,
                    self.workspace_menu_selected,
                    direction,
                );
                if let Some(index) = self.workspace_menu_selected {
                    self.workspace_menu_scroll
                        .scroll_to_item(self.context_menu_scroll_index(index));
                }
                cx.notify();
            }
            MenuKey::Activate => {
                if let Some((action, _, _)) = self
                    .workspace_menu_selected
                    .and_then(|index| actions.get(index))
                {
                    window.focus(&self.focus_handle);
                    self.activate_toolbar_format_action(*action, cx);
                }
            }
            MenuKey::Tab => self.close_context_menu(cx),
            _ => {}
        }
    }

    fn resource_menu_rows_for_current(&self) -> Option<Vec<ResourceMenuRow>> {
        self.resource_menu_rows_for_kind(&self.context_menu.as_ref()?.kind)
    }

    fn resource_menu_rows_for_kind(&self, kind: &ContextMenuKind) -> Option<Vec<ResourceMenuRow>> {
        match kind {
            ContextMenuKind::FileTreeResource {
                resource,
                is_dir,
                is_root,
                generation,
            } => Some(self.file_tree_resource_menu_rows(
                resource.clone(),
                *is_dir,
                *is_root,
                *generation,
            )),
            ContextMenuKind::SidebarStarred { path } => Some(self.starred_sidebar_menu_rows(path)),
            _ => None,
        }
    }

    fn pdf_menu_enabled(&self, kind: &ContextMenuKind, cx: &gpui::App) -> [bool; 2] {
        let ContextMenuKind::Pdf {
            tab_id,
            content_id,
            image,
        } = kind
        else {
            return [false; 2];
        };
        let reader = self
            .pdf_menu_view(tab_id, *content_id, cx)
            .map(|view| view.read(cx));
        if image.is_some() {
            let enabled = reader.is_some_and(|view| !view.image_exporting());
            [enabled, enabled]
        } else {
            let has_text = reader.is_some_and(|view| {
                view.text
                    .as_ref()
                    .is_some_and(|pages| pages.iter().any(|page| !page.text.is_empty()))
            });
            [
                has_text && reader.is_some_and(|view| view.has_selection()),
                has_text,
            ]
        }
    }

    fn activate_pdf_menu_item(
        &mut self,
        kind: &ContextMenuKind,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        if !self
            .pdf_menu_enabled(kind, cx)
            .get(index)
            .copied()
            .unwrap_or(false)
        {
            self.notify_error(self.t(crate::i18n::TextKey::Unavailable).to_owned(), cx);
            return;
        }
        let ContextMenuKind::Pdf {
            tab_id,
            content_id,
            image,
        } = kind
        else {
            return;
        };
        let Some(view) = self.pdf_menu_view(tab_id, *content_id, cx).cloned() else {
            self.notify_error(self.t(crate::i18n::TextKey::Unavailable).to_owned(), cx);
            return;
        };
        self.close_context_menu(cx);
        if let Some((page, image)) = image {
            view.update(cx, |view, cx| {
                view.export_image(*page, *image, index == 0, cx)
            });
        } else if index == 0 {
            if let Some(text) = view.read(cx).selected_text() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        } else {
            view.update(cx, |view, cx| view.select_all(cx));
        }
    }

    pub(super) fn on_pdf_menu_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::ui::interaction::{MenuKey, menu_key};
        if self.dialog.is_some() {
            return;
        }
        let Some(kind @ ContextMenuKind::Pdf { .. }) =
            self.context_menu.as_ref().map(|menu| menu.kind.clone())
        else {
            return;
        };
        let key = menu_key(event);
        if matches!(key, MenuKey::Modified) {
            self.close_context_menu(cx);
            return;
        }
        if matches!(key, MenuKey::Escape) {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        if self.context_menu_opacity_target == 0.0 {
            return;
        }
        match key {
            MenuKey::Move(direction) => {
                let indices: Vec<_> = self
                    .pdf_menu_enabled(&kind, cx)
                    .into_iter()
                    .enumerate()
                    .filter_map(|(index, enabled)| enabled.then_some(index))
                    .collect();
                self.workspace_menu_selected = crate::ui::interaction::menu_selection(
                    &indices,
                    self.workspace_menu_selected,
                    direction,
                );
                if let Some(index) = self.workspace_menu_selected {
                    self.workspace_menu_scroll
                        .scroll_to_item(self.context_menu_scroll_index(index));
                }
                cx.notify();
            }
            MenuKey::Activate => {
                if let Some(index) = self.workspace_menu_selected {
                    self.activate_pdf_menu_item(&kind, index, cx);
                }
            }
            MenuKey::Tab => self.close_context_menu(cx),
            _ => {}
        }
    }
    pub(super) fn on_tab_menu_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::ui::interaction::{MenuKey, menu_key};
        if self.dialog.is_some() {
            return;
        }
        let Some(ContextMenuKind::Tab { tab_id }) =
            self.context_menu.as_ref().map(|menu| menu.kind.clone())
        else {
            return;
        };
        let key = menu_key(event);
        if matches!(key, MenuKey::Modified) {
            self.close_context_menu(cx);
            return;
        }
        if matches!(key, MenuKey::Escape) {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        if self.context_menu_opacity_target == 0.0 {
            return;
        }
        let rows = self.tab_menu_rows(&tab_id);
        let submenu_open = matches!(
            &self.context_submenu,
            Some(ContextMenuKind::Export { source: ExportMenuSource::Tab(id) }) if id == &tab_id
        );
        match key {
            MenuKey::Move(direction) if submenu_open => {
                let indices: Vec<_> = (0..export_menu_options().len()).collect();
                self.resource_export_selected = crate::ui::interaction::menu_selection(
                    &indices,
                    self.resource_export_selected,
                    direction,
                );
                if let Some(index) = self.resource_export_selected {
                    self.resource_export_scroll
                        .scroll_to_item(self.context_menu_scroll_index(index));
                }
                cx.notify();
            }
            MenuKey::Move(direction) => {
                let indices: Vec<_> = rows
                    .iter()
                    .enumerate()
                    .filter_map(|(index, row)| row.action.as_ref().map(|_| index))
                    .collect();
                let current = rows
                    .iter()
                    .position(|row| row.action.is_some() && row.action == self.tab_menu_selected);
                if let Some(index) =
                    crate::ui::interaction::menu_selection(&indices, current, direction)
                {
                    self.tab_menu_selected = rows[index].action.clone();
                    self.context_menu_pane_target = self
                        .tab_menu_selected
                        .as_ref()
                        .and_then(TabMenuAction::pane_target);
                    self.workspace_menu_scroll
                        .scroll_to_item(self.context_menu_scroll_index(index));
                }
                cx.notify();
            }
            MenuKey::CloseSubmenu if submenu_open => self.dismiss_export_submenu(cx),
            MenuKey::OpenSubmenu | MenuKey::Activate => {
                let Some(action) = self.tab_menu_selected.clone() else {
                    return;
                };
                if !rows.iter().any(|row| row.action.as_ref() == Some(&action)) {
                    self.notify_error(self.t(crate::i18n::TextKey::Unavailable).to_owned(), cx);
                    return;
                }
                if matches!(action, TabMenuAction::Export(..)) {
                    if submenu_open {
                        if matches!(key, MenuKey::Activate)
                            && let Some(option) = self
                                .resource_export_selected
                                .and_then(|index| export_menu_options().get(index).copied())
                        {
                            self.activate_export_menu_option(
                                &ExportMenuSource::Tab(tab_id),
                                option,
                                cx,
                            );
                        }
                    } else {
                        self.context_submenu = Some(ContextMenuKind::Export {
                            source: ExportMenuSource::Tab(tab_id),
                        });
                        self.context_submenu_aim = None;
                        self.context_submenu_hovered = false;
                        self.resource_export_selected = Some(0);
                        self.resource_export_scroll
                            .scroll_to_item(self.context_menu_scroll_index(0));
                        cx.notify();
                    }
                } else if matches!(key, MenuKey::Activate) && !submenu_open {
                    self.activate_tab_menu_action(&tab_id, &action, window, cx);
                }
            }
            MenuKey::Tab => self.close_context_menu(cx),
            _ => {}
        }
    }

    fn context_menu_scroll_index(&self, row: usize) -> usize {
        let has_surface_highlight = self.styles.ui.base_spec.appearance.corners
            != crate::style::UiCorners::Full
            && self.styles.context_menu.menu_specular_highlight.a > 0.0;
        row + usize::from(has_surface_highlight)
    }

    fn report_changed_resource_menu(&mut self, entry: &ResourceMenuEntry, cx: &mut Context<Self>) {
        self.notify_error(
            format!(
                "{}: {}",
                self.t(crate::i18n::TextKey::Unavailable),
                self.resource_path_text(&entry.resource, false)
            ),
            cx,
        );
    }

    pub(super) fn on_resource_menu_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::ui::interaction::{MenuKey, menu_key};

        if self.dialog.is_some() {
            return;
        }
        let Some(rows) = self.resource_menu_rows_for_current() else {
            return;
        };
        let key = menu_key(event);
        if matches!(key, MenuKey::Modified) {
            self.close_context_menu(cx);
            return;
        }
        if matches!(key, MenuKey::Escape) {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        if self.context_menu_opacity_target == 0.0 {
            return;
        }
        let submenu_open = matches!(
            &self.context_submenu,
            Some(ContextMenuKind::Export {
                source: ExportMenuSource::Resource(_)
            })
        );
        match key {
            MenuKey::Move(direction) => {
                if submenu_open {
                    let indices: Vec<_> = (0..export_menu_options().len()).collect();
                    self.resource_export_selected = crate::ui::interaction::menu_selection(
                        &indices,
                        self.resource_export_selected,
                        direction,
                    );
                    if let Some(index) = self.resource_export_selected {
                        self.resource_export_scroll
                            .scroll_to_item(self.context_menu_scroll_index(index));
                    }
                } else {
                    let indices: Vec<_> = rows
                        .iter()
                        .enumerate()
                        .filter_map(|(index, row)| row.entry.as_ref().map(|_| index))
                        .collect();
                    let current = rows.iter().position(|row| {
                        row.entry.is_some() && row.entry == self.resource_menu_selected
                    });
                    if let Some(index) =
                        crate::ui::interaction::menu_selection(&indices, current, direction)
                    {
                        self.resource_menu_selected = rows[index].entry.clone();
                        self.workspace_menu_scroll
                            .scroll_to_item(self.context_menu_scroll_index(index));
                    }
                }
                cx.notify();
            }
            MenuKey::CloseSubmenu if submenu_open => {
                self.context_submenu = None;
                self.context_submenu_aim = None;
                self.context_submenu_hovered = false;
                self.resource_export_selected = None;
                cx.notify();
            }
            MenuKey::OpenSubmenu | MenuKey::Activate => {
                let Some(entry) = self.resource_menu_selected.clone() else {
                    return;
                };
                if !rows.iter().any(|row| row.entry.as_ref() == Some(&entry)) {
                    self.report_changed_resource_menu(&entry, cx);
                    return;
                }
                if !self.validate_resource_menu(&entry.resource, entry.generation, cx) {
                    return;
                }
                if entry.action == file_tree::ResourceMenuAction::Export {
                    if submenu_open {
                        if matches!(key, MenuKey::Activate)
                            && let Some(option) = self
                                .resource_export_selected
                                .and_then(|index| export_menu_options().get(index).copied())
                        {
                            let source = ExportMenuSource::Resource(entry.resource);
                            self.activate_export_menu_option(&source, option, cx);
                        }
                    } else {
                        self.context_submenu = Some(ContextMenuKind::Export {
                            source: ExportMenuSource::Resource(entry.resource),
                        });
                        self.context_submenu_aim = None;
                        self.context_submenu_hovered = false;
                        self.resource_export_selected = Some(0);
                        self.resource_export_scroll
                            .scroll_to_item(self.context_menu_scroll_index(0));
                        cx.notify();
                    }
                } else if matches!(key, MenuKey::Activate) && !submenu_open {
                    self.close_context_menu(cx);
                    self.activate_resource_menu_entry(&entry, window, cx);
                }
            }
            MenuKey::Tab => self.close_context_menu(cx),
            _ => {}
        }
    }

    fn menu_item_selected(&self, behavior: &MenuItemBehavior) -> bool {
        match behavior {
            MenuItemBehavior::Workspace(index) => self.workspace_menu_selected == Some(*index),
            MenuItemBehavior::Resource(entry) => {
                self.resource_menu_selected.as_ref() == Some(entry)
            }
            MenuItemBehavior::ResourceExport(index) => {
                self.resource_export_selected == Some(*index)
                    && matches!(self.context_submenu, Some(ContextMenuKind::Export { .. }))
            }
            MenuItemBehavior::Tab(action) => self.tab_menu_selected.as_ref() == Some(action),
            MenuItemBehavior::DismissExport | MenuItemBehavior::PreserveExport => false,
        }
    }

    fn select_menu_item(&mut self, behavior: &MenuItemBehavior, cx: &mut Context<Self>) {
        let changed = match behavior {
            MenuItemBehavior::Workspace(index) => {
                let previous_target = self.context_menu_pane_target;
                let changed = self.workspace_menu_selected != Some(*index);
                self.workspace_menu_selected = Some(*index);
                self.workspace_menu_action_selected = self
                    .context_menu
                    .as_ref()
                    .and_then(|menu| workspace_menu_actions(&menu.kind, self))
                    .and_then(|actions| actions.get(*index).cloned());
                self.context_menu_pane_target = self
                    .workspace_menu_action_selected
                    .as_ref()
                    .and_then(WorkspaceMenuAction::pane_target);
                changed || previous_target != self.context_menu_pane_target
            }
            MenuItemBehavior::Resource(entry) => {
                let changed = self.resource_menu_selected.as_ref() != Some(entry);
                if changed {
                    self.resource_menu_selected = Some(entry.clone());
                    self.resource_export_selected = None;
                }
                changed
            }
            MenuItemBehavior::ResourceExport(index) => {
                let changed = self.resource_export_selected != Some(*index);
                self.resource_export_selected = Some(*index);
                changed
            }
            MenuItemBehavior::Tab(action) => {
                let previous_target = self.context_menu_pane_target;
                let changed = self.tab_menu_selected.as_ref() != Some(action);
                self.tab_menu_selected = Some(action.clone());
                self.context_menu_pane_target = action.pane_target();
                if changed {
                    self.resource_export_selected = None;
                }
                changed || previous_target != self.context_menu_pane_target
            }
            MenuItemBehavior::DismissExport | MenuItemBehavior::PreserveExport => false,
        };
        if changed {
            cx.notify();
        }
    }

    pub(super) fn on_workspace_menu_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::ui::interaction::{MenuKey, menu_key};

        if self.dialog.is_some() {
            return;
        }
        let Some(actions) = self
            .context_menu
            .as_ref()
            .and_then(|menu| workspace_menu_actions(&menu.kind, self))
        else {
            return;
        };
        let key = menu_key(event);
        if matches!(key, MenuKey::Modified) {
            self.close_context_menu(cx);
            return;
        }
        if matches!(key, MenuKey::Escape) {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        if self.context_menu_opacity_target == 0.0 {
            return;
        }
        match key {
            MenuKey::Move(direction) => {
                let indices: Vec<_> = (0..actions.len()).collect();
                self.workspace_menu_selected = crate::ui::interaction::menu_selection(
                    &indices,
                    self.workspace_menu_selected,
                    direction,
                );
                self.workspace_menu_action_selected = self
                    .workspace_menu_selected
                    .and_then(|index| actions.get(index).cloned());
                self.context_menu_pane_target = self
                    .workspace_menu_selected
                    .and_then(|index| actions.get(index))
                    .and_then(WorkspaceMenuAction::pane_target);
                if let Some(index) = self.workspace_menu_selected {
                    let has_surface_highlight = self.styles.ui.base_spec.appearance.corners
                        != crate::style::UiCorners::Full
                        && self.styles.context_menu.menu_specular_highlight.a > 0.0;
                    let has_separator = index >= 4
                        && self.context_menu.as_ref().is_some_and(|menu| {
                            matches!(
                                menu.kind,
                                ContextMenuKind::SidebarSort { file_list: true }
                                    | ContextMenuKind::Terminal { .. }
                            )
                        });
                    let has_move_separator = index >= 8
                        && self.context_menu.as_ref().is_some_and(|menu| {
                            matches!(menu.kind, ContextMenuKind::Terminal { .. })
                        });
                    self.workspace_menu_scroll.scroll_to_item(
                        index
                            + usize::from(has_surface_highlight)
                            + usize::from(has_separator)
                            + usize::from(has_move_separator),
                    );
                }
                cx.notify();
            }
            MenuKey::Activate => {
                if let Some(action) = self.workspace_menu_action_selected.clone() {
                    if !actions.contains(&action) {
                        self.notify_error(self.t(crate::i18n::TextKey::Unavailable).to_owned(), cx);
                        return;
                    }
                    self.close_context_menu(cx);
                    action.activate(self, window, cx);
                }
            }
            MenuKey::Tab => self.close_context_menu(cx),
            _ => {}
        }
    }

    fn render_table_structure_menu(
        &self,
        selection: TableMenuSelection,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        use crate::i18n::TextKey;
        let TableMenuSelection {
            table,
            rows,
            columns,
            first_row,
            last_row,
            first_column,
            last_column,
            is_front_matter,
            border_axis,
        } = selection;
        let layout = TableMenuLayout::new(is_front_matter);
        let mut items = Vec::new();
        if layout.alignment {
            for (label, align, icon) in [
                (
                    TextKey::AlignLeft,
                    crate::markdown::TableAlign::Left,
                    TABLE_ALIGN_LEFT_SVG,
                ),
                (
                    TextKey::AlignCenter,
                    crate::markdown::TableAlign::Center,
                    TABLE_ALIGN_CENTER_SVG,
                ),
                (
                    TextKey::AlignRight,
                    crate::markdown::TableAlign::Right,
                    TABLE_ALIGN_RIGHT_SVG,
                ),
            ] {
                let columns = columns.clone();
                items.push(self.render_context_menu_item_with_icon(
                    self.t(label),
                    icon,
                    false,
                    cx,
                    move |this, _, cx| this.table_set_columns_alignment(table, &columns, align, cx),
                ));
            }
            items.push(self.render_context_menu_separator());
        }
        if layout.rows {
            for (label, row, above) in [
                (TextKey::AddRowAbove, first_row, true),
                (TextKey::AddRowBelow, last_row, false),
            ] {
                items.push(self.render_context_menu_item_with_icon(
                    self.t(label),
                    TABLE_ROWS_SVG,
                    false,
                    cx,
                    move |this, _, cx| this.table_insert_row(table, row, above, cx),
                ));
            }
        }
        if layout.columns {
            for (label, column, left) in [
                (TextKey::AddColumnLeft, first_column, true),
                (TextKey::AddColumnRight, last_column, false),
            ] {
                items.push(self.render_context_menu_item_with_icon(
                    self.t(label),
                    TABLE_COLUMNS_SVG,
                    false,
                    cx,
                    move |this, _, cx| this.table_insert_column(table, column, left, cx),
                ));
            }
        }
        if layout.rows || layout.columns {
            items.push(self.render_context_menu_separator());
        }
        if layout.rows {
            items.push(self.render_context_menu_item_with_icon(
                self.t(TextKey::DeleteRow),
                TABLE_DELETE_SVG,
                false,
                cx,
                move |this, _, cx| {
                    if border_axis == Some(false) {
                        this.delete_table_border_selection(cx);
                    } else {
                        this.table_delete_rows(table, &rows, cx);
                    }
                },
            ));
        }
        if layout.columns {
            items.push(self.render_context_menu_item_with_icon(
                self.t(TextKey::DeleteColumn),
                TABLE_DELETE_SVG,
                false,
                cx,
                move |this, _, cx| {
                    if border_axis == Some(true) {
                        this.delete_table_border_selection(cx);
                    } else {
                        this.table_delete_columns(table, &columns, cx);
                    }
                },
            ));
        }
        if layout.rows || layout.columns {
            items.push(self.render_context_menu_separator());
        }
        items.push(self.render_context_menu_item_with_icon(
            self.t(if is_front_matter {
                TextKey::DeleteFrontMatter
            } else {
                TextKey::DeleteTable
            }),
            TABLE_GRID_SVG,
            false,
            cx,
            move |this, _, cx| this.table_delete_table(table, cx),
        ));
        items
    }

    fn render_table_cells_context_menu(
        &self,
        table: usize,
        row: usize,
        col: usize,
        border_axis: Option<bool>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut items = Vec::new();
        items.push(self.render_context_menu_item_with_icon(
            self.t(crate::i18n::TextKey::Copy),
            MENU_COPY_SVG_PATH,
            false,
            cx,
            move |this, _, cx| {
                if border_axis.is_none()
                    && this.table_cell_selection.is_none()
                    && this.cursor.has_selection()
                {
                    this.copy_selection_to_clipboard(cx);
                    return;
                }
                let text = if border_axis.is_some() {
                    this.copy_table_border_selection()
                } else {
                    this.ensure_table_cell_context_selection(table, row, col);
                    this.copy_table_cell_selection()
                };
                if let Some(text) = text {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                }
            },
        ));
        items.push(self.render_context_menu_item_with_icon(
            self.t(crate::i18n::TextKey::Cut),
            MENU_CLIP_SVG_PATH,
            false,
            cx,
            move |this, _, cx| {
                if border_axis.is_none()
                    && this.table_cell_selection.is_none()
                    && this.cursor.has_selection()
                {
                    this.cut_selection_to_clipboard(cx);
                    return;
                }
                if border_axis.is_some() {
                    this.cut_table_border_selection(cx);
                } else {
                    this.ensure_table_cell_context_selection(table, row, col);
                    this.cut_table_cell_selection(cx);
                }
            },
        ));
        if TableMenuLayout::new(self.block_is_front_matter(table)).paste_insert {
            items.push(self.render_context_menu_item_with_icon(
                crate::i18n::table_paste_label(self.ui_language, false),
                MENU_PASTE_SVG_PATH,
                false,
                cx,
                move |this, _, cx| {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        if border_axis.is_some() {
                            this.paste_table_border_selection(&text, cx);
                        } else {
                            this.ensure_table_cell_context_selection(table, row, col);
                            this.paste_table_cell_selection(&text, false, cx);
                        }
                    }
                },
            ));
        }
        items.push(self.render_context_menu_item_with_icon(
            crate::i18n::table_paste_label(self.ui_language, true),
            MENU_PASTE_SVG_PATH,
            false,
            cx,
            move |this, _, cx| {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    if border_axis.is_some() {
                        this.paste_table_border_selection_overwrite(&text, cx);
                    } else {
                        this.ensure_table_cell_context_selection(table, row, col);
                        this.paste_table_cell_selection(&text, true, cx);
                    }
                }
            },
        ));
        items.push(self.render_context_menu_separator());
        items.push(self.render_context_menu_item_with_icon(
            crate::i18n::table_clear_cells_label(self.ui_language),
            TABLE_DELETE_SVG,
            true,
            cx,
            move |this, _, cx| {
                if border_axis.is_some() {
                    this.clear_table_border_selection(cx);
                } else {
                    this.ensure_table_cell_context_selection(table, row, col);
                    this.clear_table_cell_selection(cx);
                }
            },
        ));
        items
    }

    fn suppress_editor_mouse_up_for_current_menu_event(&mut self, cx: &mut Context<Self>) {
        self.suppress_next_editor_mouse_up = true;
        let editor = cx.entity().clone();
        cx.defer(move |cx| {
            editor.update(cx, |this, _| {
                this.suppress_next_editor_mouse_up = false;
            });
        });
    }

    pub(crate) fn open_context_menu(
        &mut self,
        menu: ContextMenu,
        clear_sidebar_edit: bool,
        cx: &mut Context<Self>,
    ) {
        self.selection_toolbar_menu_hover = SelectionToolbarMenuHover::default();
        self.table_adjustment_menu = TableAdjustmentMenu::default();
        self.inline_format_toolbar_menu_open = false;
        self.context_menu = Some(menu);
        self.generic_menu = GenericMenuState::default();
        if self.context_menu.as_ref().is_some_and(|menu| {
            matches!(
                menu.kind,
                ContextMenuKind::Format
                    | ContextMenuKind::FormatHeading
                    | ContextMenuKind::FormatMore
                    | ContextMenuKind::Table { .. }
                    | ContextMenuKind::TableBorder { .. }
                    | ContextMenuKind::TableResize { .. }
            ) && self.slash_menu_start.is_none()
        }) {
            self.generic_menu.origin = Some(GenericMenuOrigin {
                pane: self.current_pane_id(),
                tab: self.active_tab_id.clone(),
                path: self.current_file_path.clone(),
                source: Arc::from(self.buffer.text()),
                selection: self.cursor.selection_range(),
                line: self.line_format_toolbar_line,
                cells: self.table_cell_selection.clone(),
                border: self.table_handles.selection.clone(),
                generation: self.remote_generation,
            });
        }
        self.workspace_menu_selected = None;
        self.format_toolbar_menu_origin = None;
        self.workspace_menu_action_selected = None;
        self.workspace_menu_scroll = ScrollHandle::new();
        self.resource_menu_selected = None;
        self.tab_menu_selected = None;
        self.resource_export_selected = None;
        self.resource_export_scroll = ScrollHandle::new();
        self.context_submenu = None;
        self.context_submenu_aim = None;
        self.context_submenu_hovered = false;
        self.format_context_menu_bounds.set(None);
        self.format_heading_trigger_bounds.set(None);
        self.format_more_trigger_bounds.set(None);
        self.export_trigger_bounds.set(None);
        // Menus opened from the FileList set this back to true right after.
        self.file_list_menu_origin = false;
        if clear_sidebar_edit {
            self.sidebar_edit = None;
        }
        self.context_menu_opacity = 0.0;
        self.animate_context_menu_opacity(1.0, false, cx);
        cx.notify();
    }

    pub(super) fn open_add_workspace_menu(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.open_context_menu(
            ContextMenu {
                position,
                kind: ContextMenuKind::AddWorkspace,
            },
            false,
            cx,
        );
    }

    fn animate_context_menu_opacity(
        &mut self,
        target: f32,
        close_when_done: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.animations_enabled() {
            self.context_menu_opacity_epoch = self.context_menu_opacity_epoch.wrapping_add(1);
            self.context_menu_opacity_task = None;
            self.context_menu_opacity = target.clamp(0.0, 1.0);
            self.context_menu_opacity_target = self.context_menu_opacity;
            if close_when_done {
                self.finish_close_context_menu(cx);
            }
            cx.notify();
            return;
        }
        self.context_menu_opacity_target = target.clamp(0.0, 1.0);
        self.context_menu_opacity_epoch += 1;
        let epoch = self.context_menu_opacity_epoch;
        let start = self.context_menu_opacity.clamp(0.0, 1.0);
        let target = self.context_menu_opacity_target;
        let duration_ms = self.styles.context_menu.menu_opacity_animation_ms.max(1);

        self.context_menu_opacity_task = Some(cx.spawn(async move |this, cx| {
            let start_time = std::time::Instant::now();
            loop {
                let done = this
                    .update(cx, |this, cx| {
                        if this.context_menu_opacity_epoch != epoch {
                            return true;
                        }

                        let progress = (start_time.elapsed().as_secs_f32()
                            / (duration_ms as f32 / 1000.0))
                            .clamp(0.0, 1.0);
                        let eased = super::ease_in_out_cubic(progress);
                        this.context_menu_opacity = start + (target - start) * eased;
                        if progress >= 1.0 {
                            this.context_menu_opacity = target;
                            this.context_menu_opacity_task = None;
                            if close_when_done {
                                this.finish_close_context_menu(cx);
                            }
                            cx.notify();
                            return true;
                        }

                        cx.notify();
                        false
                    })
                    .unwrap_or(true);

                if done {
                    return;
                }

                cx.background_executor()
                    .timer(std::time::Duration::from_millis(16))
                    .await;
            }
        }));
    }

    fn finish_close_context_menu(&mut self, cx: &mut Context<Self>) {
        self.generic_menu = GenericMenuState::default();
        self.workspace_menu_selected = None;
        self.format_toolbar_menu_origin = None;
        self.workspace_menu_action_selected = None;
        self.resource_menu_selected = None;
        self.tab_menu_selected = None;
        self.resource_export_selected = None;
        self.selection_toolbar_menu_hover = SelectionToolbarMenuHover::default();
        self.table_adjustment_menu = TableAdjustmentMenu::default();
        self.inline_format_toolbar_menu_open = false;
        let had_menu = self.context_menu.take().is_some();
        let had_submenu = self.context_submenu.take().is_some();
        let had_submenu_aim = self.context_submenu_aim.take().is_some();
        let had_submenu_hovered = std::mem::replace(&mut self.context_submenu_hovered, false);
        let had_pane_target = self.context_menu_pane_target.take().is_some();
        self.table_size_hover = None;
        if had_menu || had_submenu || had_submenu_aim || had_submenu_hovered || had_pane_target {
            // Dismissing a suggestion never edits the document. Only executing a
            // slash action consumes its query.
            self.slash_menu_start = None;
            self.slash_menu_anchor = None;
            self.slash_filter.clear();
            self.clear_wiki_link_menu_state();
            cx.notify();
        }
    }

    pub(crate) fn open_starred_sidebar_context_menu(
        &mut self,
        path: PathBuf,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.open_context_menu(
            ContextMenu {
                position,
                kind: ContextMenuKind::SidebarStarred { path },
            },
            true,
            cx,
        );
    }

    fn current_wiki_link_target(&self) -> Option<Range<usize>> {
        let line = self.cursor_line();
        let decoration = self.decorations.get(line)?;
        let line_start = self.buffer.line_start(line);
        let selection = self.cursor.selection_range();
        let cursor_offset = self.cursor.offset;

        decoration
            .wiki_links
            .iter()
            .find_map(|wiki_link| {
                let full_start = line_start + wiki_link.full_range.start;
                let full_end = line_start + wiki_link.full_range.end;
                let cursor_in_link = cursor_offset >= full_start && cursor_offset <= full_end;
                let selection_in_link = selection.start >= full_start && selection.end <= full_end;
                (cursor_in_link || selection_in_link).then_some(full_start..full_end)
            })
            .or_else(|| {
                let line_content = self.buffer.line_content(line);
                let cursor_col = cursor_offset
                    .saturating_sub(line_start)
                    .min(line_content.len());
                let selection_start_col = selection
                    .start
                    .saturating_sub(line_start)
                    .min(line_content.len());
                let selection_end_col = selection
                    .end
                    .saturating_sub(line_start)
                    .min(line_content.len());
                current_raw_wiki_link_range(
                    Some(decoration),
                    line_content,
                    cursor_col,
                    selection_start_col,
                    selection_end_col,
                )
                .map(|range| line_start + range.start..line_start + range.end)
            })
    }

    pub(crate) fn current_heading_action(&self) -> Option<FormatMenuAction> {
        match self
            .markdown_edit_decoration(self.cursor_line())?
            .block_type
        {
            BlockType::Heading(1) => Some(FormatMenuAction::Heading1),
            BlockType::Heading(2) => Some(FormatMenuAction::Heading2),
            BlockType::Heading(3) => Some(FormatMenuAction::Heading3),
            BlockType::Heading(4) => Some(FormatMenuAction::Heading4),
            BlockType::Heading(5) => Some(FormatMenuAction::Heading5),
            BlockType::Heading(6) => Some(FormatMenuAction::Heading6),
            _ => None,
        }
    }

    pub(super) fn image_menu_target_on_line(&self, line: usize) -> Option<ImageMenuTarget> {
        let decoration = self.markdown_edit_decoration(line)?;
        decoration
            .inline_spans
            .iter()
            .find(|span| span.kind == InlineKind::Image)?;
        let line_start = self.buffer.line_start(line);
        let line_content = self.buffer.line_content(line);
        let (full_range, desc_range, url_range) = image_markdown_ranges(line_content)?;

        Some(ImageMenuTarget {
            line,
            full_range: line_start + full_range.start..line_start + full_range.end,
            desc_range: line_start + desc_range.start..line_start + desc_range.end,
            url_range: line_start + url_range.start..line_start + url_range.end,
        })
    }

    fn current_image_menu_target(&self) -> Option<ImageMenuTarget> {
        let line = self.cursor_line();
        let target = self.image_menu_target_on_line(line)?;
        let selection = self.cursor.selection_range();
        let cursor_offset = self.cursor.offset;
        let selected_image =
            selection.start == target.full_range.start && selection.end == target.full_range.end;
        let cursor_in_image =
            cursor_offset >= target.full_range.start && cursor_offset <= target.full_range.end;
        if !selected_image && !cursor_in_image {
            return None;
        }

        Some(target)
    }

    pub(super) fn set_selection_range(&mut self, range: Range<usize>) {
        self.cursor.anchor = range.start.min(self.buffer.len());
        self.cursor.offset = range.end.min(self.buffer.len());
        self.scroll_to_cursor();
    }

    pub(super) fn copy_text_to_clipboard(&mut self, text: String, cx: &mut Context<Self>) {
        self.context_menu = None;
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        cx.notify();
    }

    pub(super) fn copy_active_image_to_clipboard(&mut self, cx: &mut Context<Self>) {
        if self
            .active_tab_index()
            .is_some_and(|index| self.tabs[index].is_remote)
        {
            self.copy_remote_image(None, cx);
            return;
        }
        let Some(path) = self.current_file_path.clone() else {
            self.context_menu = None;
            cx.notify();
            return;
        };
        self.copy_image_path_to_clipboard(&path, cx);
    }

    fn copy_image_path_to_clipboard(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.copy_local_image_source_to_clipboard(path.to_string_lossy().into_owned(), cx);
    }

    fn copy_local_image_source_to_clipboard(&mut self, source: String, cx: &mut Context<Self>) {
        let path = PathBuf::from(&source);
        let file_dir = self
            .current_file_path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let mut roots = self.workspaces.clone();
        if !self.sidebar_root.as_os_str().is_empty() && !roots.contains(&self.sidebar_root) {
            roots.push(self.sidebar_root.clone());
        }
        self.context_menu = None;
        cx.spawn(async move |this, cx| {
            let read_path = path.clone();
            let image =
                crate::platform::fs_task::run("copy image to clipboard", path.clone(), move || {
                    let path = helpers::resolve_image_to_path(&source, file_dir.as_ref(), &roots)
                        .ok_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            crate::i18n::runtime::rt!(FileMissing, read_path.display()),
                        )
                    })?;
                    let ext = path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .map(|ext| ext.to_ascii_lowercase());
                    let format = match ext.as_deref() {
                        Some("png") => Some(ImageFormat::Png),
                        Some("jpg" | "jpeg") => Some(ImageFormat::Jpeg),
                        Some("webp") => Some(ImageFormat::Webp),
                        Some("gif") => Some(ImageFormat::Gif),
                        Some("svg") => Some(ImageFormat::Svg),
                        Some("bmp") => Some(ImageFormat::Bmp),
                        Some("tif" | "tiff") => Some(ImageFormat::Tiff),
                        _ => None,
                    };
                    let bytes = moeka_fs::local::native::read(&path)?;
                    let image = if let Some(format) = format {
                        Image::from_bytes(format, bytes)
                    } else {
                        let decoded = crate::platform::image_decode::decode(&bytes, ext.as_deref())
                            .map_err(std::io::Error::other)?;
                        let mut png = Cursor::new(Vec::new());
                        decoded
                            .write_to(&mut png, image::ImageFormat::Png)
                            .map_err(std::io::Error::other)?;
                        Image::from_bytes(ImageFormat::Png, png.into_inner())
                    };
                    Ok(image)
                })
                .await;
            this.update(cx, |editor, cx| {
                match image {
                    Ok(image) => cx.write_to_clipboard(ClipboardItem::new_image(&image)),
                    Err(error) => {
                        editor.copy_text_to_clipboard(path.to_string_lossy().into_owned(), cx);
                        editor.notify_diagnostic(error, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn current_markdown_image_path(&self) -> Option<PathBuf> {
        if self
            .active_tab_index()
            .is_some_and(|index| self.tabs[index].is_remote)
        {
            return None;
        }
        let raw_path = self.current_markdown_image_source()?;
        if helpers::is_remote_image_url(raw_path) {
            return None;
        }
        lexical_menu_image_path(
            raw_path,
            self.current_file_path.as_deref().and_then(Path::parent),
            self.workspaces.first().map(PathBuf::as_path).or_else(|| {
                (!self.sidebar_root.as_os_str().is_empty()).then_some(self.sidebar_root.as_path())
            }),
        )
    }

    fn current_markdown_image_source(&self) -> Option<&str> {
        let target = self.current_image_menu_target()?;
        self.decorations.get(target.line)?.image_path.as_deref()
    }

    fn copy_markdown_image_to_clipboard(&mut self, source: String, cx: &mut Context<Self>) {
        if self
            .active_tab_index()
            .is_some_and(|index| self.tabs[index].is_remote)
            && !helpers::is_remote_image_url(&source)
        {
            self.copy_remote_image(Some(source), cx);
            return;
        }
        if !helpers::is_remote_image_url(&source) {
            self.copy_local_image_source_to_clipboard(source, cx);
            return;
        }

        self.context_menu = None;
        cx.spawn(async move |this, cx| {
            let source_for_download = source.clone();
            let image = cx
                .background_executor()
                .spawn(async move {
                    let response = ureq::AgentBuilder::new()
                        .timeout(crate::platform::fs_task::DEFAULT_TIMEOUT)
                        .build()
                        .get(&source_for_download)
                        .call()?;
                    let mut bytes = Vec::new();
                    std::io::Read::read_to_end(&mut response.into_reader(), &mut bytes)?;
                    let path = source_for_download
                        .split(['?', '#'])
                        .next()
                        .unwrap_or(source_for_download.as_str());
                    if path.to_ascii_lowercase().ends_with(".svg") {
                        return Ok::<_, anyhow::Error>(Image::from_bytes(ImageFormat::Svg, bytes));
                    }
                    let decoded = crate::platform::image_decode::decode(
                        &bytes,
                        std::path::Path::new(path)
                            .extension()
                            .and_then(|extension| extension.to_str()),
                    )?;
                    let mut png = Cursor::new(Vec::new());
                    decoded.write_to(&mut png, image::ImageFormat::Png)?;
                    Ok(Image::from_bytes(ImageFormat::Png, png.into_inner()))
                })
                .await;

            let _ = this.update(cx, |editor, cx| {
                match image {
                    Ok(image) => cx.write_to_clipboard(ClipboardItem::new_image(&image)),
                    Err(error) => {
                        editor.notify_error(
                            format!(
                                "{} {source}: {error:#}",
                                editor.message(crate::i18n::MessageKey::CopyImageFailed)
                            ),
                            cx,
                        );
                    }
                }
                editor.context_menu = None;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn context_menu_icon_path(&self, label: &str) -> Option<&'static str> {
        let delete_prefix = format!("{} (", self.t(crate::i18n::TextKey::Delete));
        let counted = |key: crate::i18n::TextKey| {
            let base = self.t(key);
            label == base || label.starts_with(&format!("{base} ("))
        };
        match label {
            current if current == self.t(crate::i18n::TextKey::NewFile) => {
                Some(MENU_NEW_FILE_SVG_PATH)
            }
            current if current == self.t(crate::i18n::TextKey::MenuNewFolder) => {
                Some(MENU_NEW_FOLDER_SVG_PATH)
            }
            current if current == self.t(crate::i18n::TextKey::Rename) => {
                Some(MENU_RENAME_SVG_PATH)
            }
            _ if counted(crate::i18n::TextKey::Cut) => Some(MENU_CLIP_SVG_PATH),
            _ if counted(crate::i18n::TextKey::Copy) => Some(MENU_COPY_SVG_PATH),
            _ if counted(crate::i18n::TextKey::Paste) => Some(MENU_PASTE_SVG_PATH),
            current if current == self.t(crate::i18n::TextKey::CollapseAllDirectories) => {
                Some(MENU_FOLD_SVG_PATH)
            }
            current if current == self.t(crate::i18n::TextKey::ExpandAllDirectories) => {
                Some(MENU_EXPAND_SVG_PATH)
            }
            current if current == self.t(crate::i18n::TextKey::RevealInFinder) => {
                Some(MENU_LOCATE_SVG_PATH)
            }
            _ if counted(crate::i18n::TextKey::Star) => Some(MENU_STAR_SVG_PATH),
            _ if counted(crate::i18n::TextKey::Unstar) => Some(MENU_UNSTAR_SVG_PATH),
            current if current == self.t(crate::i18n::TextKey::PinTab) => Some(MENU_PIN_SVG_PATH),
            current if current == self.t(crate::i18n::TextKey::UnpinTab) => {
                Some(MENU_UNPIN_SVG_PATH)
            }
            current if current == self.t(crate::i18n::TextKey::RevealInFileTree) => {
                Some(MENU_LOCATE_TREE_SVG_PATH)
            }
            current if current == crate::i18n::add_file_to_chat_label(self.ui_language) => {
                Some(MENU_AT_SVG_PATH)
            }
            current if current == crate::i18n::add_selection_to_chat_label(self.ui_language) => {
                Some(CHAT_SVG_PATH)
            }
            _ if label == self.t(crate::i18n::TextKey::Delete)
                || label.starts_with(&delete_prefix) =>
            {
                Some(MENU_DELETE_SVG_PATH)
            }
            _ => None,
        }
    }

    fn format_action_label(&self, action: FormatMenuAction) -> String {
        match action {
            FormatMenuAction::Cut => self.t(crate::i18n::TextKey::Cut).to_string(),
            FormatMenuAction::Copy => self.t(crate::i18n::TextKey::Copy).to_string(),
            FormatMenuAction::Paste => self.t(crate::i18n::TextKey::Paste).to_string(),
            FormatMenuAction::Heading1 => crate::i18n::heading_level_label(self.ui_language, 1),
            FormatMenuAction::Heading2 => crate::i18n::heading_level_label(self.ui_language, 2),
            FormatMenuAction::Heading3 => crate::i18n::heading_level_label(self.ui_language, 3),
            FormatMenuAction::Heading4 => crate::i18n::heading_level_label(self.ui_language, 4),
            FormatMenuAction::Heading5 => crate::i18n::heading_level_label(self.ui_language, 5),
            FormatMenuAction::Heading6 => crate::i18n::heading_level_label(self.ui_language, 6),
            FormatMenuAction::Paragraph => self.t(crate::i18n::TextKey::Paragraph).to_string(),
            FormatMenuAction::Bold => self.t(crate::i18n::TextKey::Bold).to_string(),
            FormatMenuAction::Italic => self.t(crate::i18n::TextKey::Italic).to_string(),
            FormatMenuAction::Strikethrough => {
                self.t(crate::i18n::TextKey::Strikethrough).to_string()
            }
            FormatMenuAction::Underline => self.extra_format_action_label(action).to_string(),
            FormatMenuAction::InlineCode => self.t(crate::i18n::TextKey::InlineCode).to_string(),
            FormatMenuAction::Highlight => self.extra_format_action_label(action).to_string(),
            FormatMenuAction::CodeBlock => self.t(crate::i18n::TextKey::CodeBlock).to_string(),
            FormatMenuAction::HorizontalRule => {
                self.t(crate::i18n::TextKey::HorizontalRule).to_string()
            }
            FormatMenuAction::Quote => self.t(crate::i18n::TextKey::Quote).to_string(),
            FormatMenuAction::UnorderedList => {
                self.t(crate::i18n::TextKey::UnorderedList).to_string()
            }
            FormatMenuAction::OrderedList => self.t(crate::i18n::TextKey::OrderedList).to_string(),
            FormatMenuAction::Todo => self.t(crate::i18n::TextKey::Todo).to_string(),
            FormatMenuAction::Link => self.t(crate::i18n::TextKey::Link).to_string(),
            FormatMenuAction::WikiLink => self.t(crate::i18n::TextKey::WikiLink).to_string(),
            FormatMenuAction::Image => self.t(crate::i18n::TextKey::Image).to_string(),
            FormatMenuAction::Table => self.t(crate::i18n::TextKey::Table).to_string(),
            FormatMenuAction::DateTime => self.t(crate::i18n::TextKey::InsertDateTime).to_string(),
            FormatMenuAction::Superscript
            | FormatMenuAction::Subscript
            | FormatMenuAction::Footnote
            | FormatMenuAction::CalloutTip => self.extra_format_action_label(action).to_string(),
            FormatMenuAction::EditImageDescription => {
                self.t(crate::i18n::TextKey::EditDescription).to_string()
            }
            FormatMenuAction::EditImageUrl => self.t(crate::i18n::TextKey::EditUrl).to_string(),
            FormatMenuAction::DeleteImage => self.t(crate::i18n::TextKey::Delete).to_string(),
            FormatMenuAction::SelectImageFile => {
                self.t(crate::i18n::TextKey::SelectImage).to_string()
            }
        }
    }

    fn extra_format_action_label(&self, action: FormatMenuAction) -> &'static str {
        let key = match action {
            FormatMenuAction::Highlight => "highlight",
            FormatMenuAction::Underline => "underline",
            FormatMenuAction::Superscript => "superscript",
            FormatMenuAction::Subscript => "subscript",
            FormatMenuAction::Footnote => "footnote",
            FormatMenuAction::CalloutTip => "callout_tip",
            _ => "",
        };
        crate::i18n::format_extra_label(self.ui_language, key)
    }

    fn more_formats_menu_label(&self) -> &'static str {
        crate::i18n::format_extra_label(self.ui_language, "more_formats")
    }

    pub(super) fn path_copy_text(&self, path: &Path, relative: bool) -> Option<String> {
        if relative {
            self.relative_path_for_path(path)
        } else {
            Some(path.display().to_string())
        }
    }

    pub(super) fn sidebar_context_paths(&self, path: &Path) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = if self.selected_sidebar_paths.contains(path) {
            self.selected_sidebar_paths.iter().cloned().collect()
        } else {
            vec![path.to_path_buf()]
        };
        paths.sort();
        paths
    }

    fn sidebar_paths_copy_text(&self, path: &Path, relative: bool) -> Option<String> {
        let mut lines = Vec::new();
        for item_path in self.sidebar_context_paths(path) {
            lines.push(self.path_copy_text(&item_path, relative)?);
        }
        Some(lines.join("\n"))
    }

    fn sidebar_counted_label(&self, label: &str, count: usize) -> String {
        if count > 1 {
            crate::i18n::action_items_label(self.ui_language, label, count)
        } else {
            label.to_string()
        }
    }

    fn replace_image_url_on_line_with_text(
        &mut self,
        line: usize,
        new_url: &str,
        cx: &mut Context<Self>,
    ) {
        let line_content = self.buffer.line_content(line).to_string();
        let line_start = self.buffer.line_start(line);
        if let Some(bracket_pos) = line_content.find("](") {
            let url_start = bracket_pos + 2;
            if let Some(close_pos) = line_content[url_start..].find(')') {
                let url_end = url_start + close_pos;
                self.checkpoint();
                self.buffer
                    .replace(line_start + url_start..line_start + url_end, new_url);
                self.reparse();
                self.pause_blinking(cx);
                self.scroll_to_cursor();
            }
        }
    }

    fn save_current_markdown_image_as(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.current_markdown_image_source().map(str::to_string) else {
            return;
        };
        let remote_source = if self
            .active_tab_index()
            .is_some_and(|index| self.tabs[index].is_remote)
            && !helpers::is_remote_image_url(&source)
        {
            let tab = &self.tabs[self.active_tab_index().expect("active remote tab")];
            let Some(workspace) = self.remote_workspace.as_ref() else {
                self.notify_error(
                    crate::i18n::remote_text(self.ui_language, "not_connected"),
                    cx,
                );
                return;
            };
            let Some(resource) = tab
                .remote
                .as_ref()
                .and_then(|state| state.resource.clone())
                .filter(|resource| {
                    !tab.remote_binding_lost
                        && resource.filesystem == *workspace.filesystem.identity()
                })
            else {
                self.notify_error(
                    crate::i18n::remote_text(self.ui_language, "remote_binding_lost"),
                    cx,
                );
                return;
            };
            Some((
                workspace.filesystem.clone(),
                resource,
                workspace.root.clone(),
                self.remote_generation,
            ))
        } else {
            None
        };
        let file = self.current_file_path.clone();
        let root = self.sidebar_root.clone();
        let workspaces = self.workspaces.clone();
        let default_name = source
            .split(['?', '#'])
            .next()
            .and_then(|path| Path::new(path).file_name())
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("image")
            .to_string();
        let directory = file
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(crate::platform::paths::home_dir)
            .unwrap_or_default();
        #[cfg(not(target_os = "macos"))]
        let title = self.t(crate::i18n::TextKey::SaveFileDialog).to_string();
        self.close_context_menu(cx);
        cx.spawn(async move |this, cx| {
            #[cfg(target_os = "macos")]
            let destination = match this.update(cx, |_, cx| {
                cx.prompt_for_new_path(&directory, Some(&default_name))
            }) {
                Ok(receiver) => receiver.await.ok().and_then(Result::ok).flatten(),
                Err(_) => None,
            };
            #[cfg(not(target_os = "macos"))]
            let destination = cx
                .background_executor()
                .spawn(async move {
                    helpers::save_file_blocking(&default_name, &title, Some(&directory))
                })
                .await;
            let Some(destination) = destination else {
                return;
            };
            if let Some((_, resource, _, generation)) = remote_source.as_ref()
                && !this
                    .update(cx, |editor, _| {
                        editor.remote_generation == *generation
                            && editor.remote_workspace.as_ref().is_some_and(|workspace| {
                                workspace.filesystem.identity() == &resource.filesystem
                            })
                    })
                    .unwrap_or(false)
            {
                return;
            }
            let path = destination.clone();
            let result =
                crate::platform::fs_task::run_anyhow("save image as", destination, move || {
                    let bytes = if let Some((filesystem, resource, root, _)) = remote_source {
                        super::remote::read_remote_relative_file(
                            &filesystem,
                            &resource,
                            &root,
                            &source,
                            64 * 1024 * 1024,
                        )?
                    } else {
                        navigation_io::read_document_image_bytes(
                            &source,
                            file.as_deref(),
                            &root,
                            &workspaces,
                        )?
                    };
                    file_ops::atomic_write(&path, &bytes)?;
                    Ok(())
                })
                .await;
            if let Err(error) = result {
                this.update(cx, |editor, cx| {
                    editor.notify_error(
                        format!(
                            "{}: {error}",
                            editor.t(crate::i18n::TextKey::FileOperationFailed)
                        ),
                        cx,
                    );
                })
                .ok();
            }
        })
        .detach();
    }

    fn pick_image_for_current_markdown_image(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.current_image_menu_target() else {
            return;
        };
        let Some(document_path) = self.current_file_path.clone() else {
            self.pick_image_for_line(target.line, cx);
            return;
        };
        let document = navigation_io::DocumentContext::capture(self);
        let original = self.buffer.line_content(target.line).to_string();
        let language = self.ui_language;

        cx.spawn(async move |this, cx| {
            #[cfg(target_os = "macos")]
            let maybe_path = match this.update(cx, |_, cx| {
                cx.prompt_for_paths(gpui::PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some(crate::i18n::MessageKey::ChooseImage.text(language).into()),
                })
            }) {
                Ok(receiver) => receiver
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .flatten()
                    .and_then(|mut paths| paths.pop())
                    .filter(|path| super::is_image_path(path)),
                Err(_) => None,
            };
            #[cfg(not(target_os = "macos"))]
            let maybe_path = cx
                .background_executor()
                .spawn(async move { helpers::pick_image_file_blocking(language) })
                .await;
            if let Some(path) = maybe_path {
                let Some(file_name) = path.file_name() else {
                    return;
                };
                let relative_path = file_name.to_string_lossy().into_owned();
                let Some(document_dir) = document_path.parent() else {
                    return;
                };
                let destination_path = document_dir.join(file_name);
                if path != destination_path {
                    let result = crate::platform::fs_task::run(
                        "copy selected image",
                        destination_path.clone(),
                        move || file_ops::copy_file_data(&path, &destination_path, true),
                    )
                    .await;
                    if let Err(error) = result {
                        this.update(cx, |editor, cx| {
                            let message = format!(
                                "{}: {error}",
                                editor.t(crate::i18n::TextKey::FileOperationFailed)
                            );
                            editor.notify_error(message, cx);
                        })
                        .ok();
                        return;
                    }
                }
                this.update(cx, |editor, cx| {
                    editor.with_pane_if_alive(document.pane_id(), |editor| {
                        if document.is_current(editor)
                            && editor.buffer.line_content(target.line) == original
                        {
                            editor.replace_image_url_on_line_with_text(
                                target.line,
                                &relative_path,
                                cx,
                            );
                        }
                    });
                })
                .ok();
            }
        })
        .detach();
    }

    fn clear_wiki_link_menu_state(&mut self) {
        self.wiki_link_start = None;
        self.wiki_link_query.clear();
        self.wiki_link_recent_task = None;
        self.wiki_link_search_task = None;
        self.wiki_link_search_results.clear();
    }

    fn wiki_link_query_end(&self, start: usize) -> Option<usize> {
        let text = self.buffer.text();
        if text.get(start..start + 2) != Some("[[") {
            return None;
        }
        let suffix = text.get(start + 2..)?;
        suffix.find("]]").map(|index| start + 2 + index)
    }

    pub(crate) fn wiki_link_result_count(&self) -> usize {
        if self
            .active_tab_index()
            .is_some_and(|index| self.tabs[index].is_remote)
        {
            return self.remote_wiki_link_results.len();
        }
        if self.wiki_link_query.trim().is_empty() {
            self.wiki_link_recent_results.len()
        } else {
            self.wiki_link_search_results.len()
        }
    }

    fn selected_wiki_link_path(&self) -> Option<PathBuf> {
        if self.wiki_link_query.trim().is_empty() {
            self.wiki_link_recent_results
                .get(self.menu_selected_index)
                .map(|candidate| candidate.path.clone())
        } else {
            self.wiki_link_search_results
                .get(self.menu_selected_index)
                .map(|result| result.path.clone())
        }
    }

    /// Detect which format action is "active" at the cursor position.
    /// Uses the markdown parser's decoration data for accurate detection.
    /// Inline syntax has priority over block-level syntax.
    /// Returns at most one active action.
    fn active_format_actions(&self) -> Vec<FormatMenuAction> {
        let cursor_line = self.cursor_line();
        let decoration = match self.markdown_edit_decoration(cursor_line) {
            Some(d) => d,
            None => return Vec::new(),
        };

        let line_start = self.buffer.line_start(cursor_line);
        let cursor_col = self.cursor.offset.saturating_sub(line_start);

        // Check inline spans (including markers) — pick the smallest (innermost) match
        let mut best_inline: Option<(usize, FormatMenuAction)> = None;
        let mut update_best_inline =
            |full_start: usize, full_end: usize, action: FormatMenuAction| {
                if cursor_col >= full_start && cursor_col <= full_end {
                    let span_len = full_end.saturating_sub(full_start);
                    if best_inline
                        .as_ref()
                        .is_none_or(|(prev_len, _)| span_len < *prev_len)
                    {
                        best_inline = Some((span_len, action));
                    }
                }
            };
        for span in &decoration.inline_spans {
            let marker_len = match &span.kind {
                InlineKind::Bold => 2,
                InlineKind::Italic => 1,
                InlineKind::Strikethrough => 2,
                InlineKind::Underline => 2,
                InlineKind::InlineCode => 1,
                InlineKind::Link => 0,
                InlineKind::Image => 0,
            };
            let full_start = span.range.start.saturating_sub(marker_len);
            let full_end = span.range.end + marker_len;
            let action = match &span.kind {
                InlineKind::Bold => Some(FormatMenuAction::Bold),
                InlineKind::Italic => Some(FormatMenuAction::Italic),
                InlineKind::Strikethrough => Some(FormatMenuAction::Strikethrough),
                InlineKind::Underline => Some(FormatMenuAction::Underline),
                InlineKind::InlineCode => Some(FormatMenuAction::InlineCode),
                InlineKind::Link => Some(FormatMenuAction::Link),
                InlineKind::Image => Some(FormatMenuAction::Image),
            };
            if let Some(action) = action {
                update_best_inline(full_start, full_end, action);
            }
        }

        for span in &decoration.highlight_spans {
            update_best_inline(
                span.start.saturating_sub(2),
                span.end.saturating_add(2),
                FormatMenuAction::Highlight,
            );
        }

        for span in &decoration.superscript_spans {
            update_best_inline(
                span.start.saturating_sub(1),
                span.end.saturating_add(1),
                FormatMenuAction::Superscript,
            );
        }

        for span in &decoration.subscript_spans {
            update_best_inline(
                span.start.saturating_sub(1),
                span.end.saturating_add(1),
                FormatMenuAction::Subscript,
            );
        }

        for footnote_reference in &decoration.footnote_references {
            update_best_inline(
                footnote_reference.full_range.start,
                footnote_reference.full_range.end,
                FormatMenuAction::Footnote,
            );
        }

        if let Some((_, action)) = best_inline {
            return vec![action];
        }

        // Fallback to block-level syntax
        let block_action = match &decoration.block_type {
            BlockType::Heading(1) => Some(FormatMenuAction::Heading1),
            BlockType::Heading(2) => Some(FormatMenuAction::Heading2),
            BlockType::Heading(3) => Some(FormatMenuAction::Heading3),
            BlockType::Heading(4) => Some(FormatMenuAction::Heading4),
            BlockType::Heading(5) => Some(FormatMenuAction::Heading5),
            BlockType::Heading(6) => Some(FormatMenuAction::Heading6),
            BlockType::Blockquote => Some(FormatMenuAction::Quote),
            BlockType::UnorderedList => Some(FormatMenuAction::UnorderedList),
            BlockType::OrderedList => Some(FormatMenuAction::OrderedList),
            BlockType::TaskList(_) => Some(FormatMenuAction::Todo),
            BlockType::CodeBlock | BlockType::CodeBlockFence => Some(FormatMenuAction::CodeBlock),
            BlockType::HorizontalRule => Some(FormatMenuAction::HorizontalRule),
            _ => None,
        };

        block_action.into_iter().collect()
    }

    fn active_format_actions_for_line(&self, line: usize) -> Vec<FormatMenuAction> {
        let Some(decoration) = self.decorations.get(line) else {
            return Vec::new();
        };

        vec![line_format_action(&decoration.block_type)]
    }

    pub(crate) fn active_inline_format_actions(&self) -> Vec<FormatMenuAction> {
        let range = self.cursor.selection_range();
        let line = self.buffer.offset_to_line_col(range.start).0;
        let Some(decoration) = self.markdown_edit_decoration(line) else {
            return Vec::new();
        };
        let line_start = self.buffer.line_start(line);
        let line_end = self.buffer.line_end(line);
        let sel_start = range.start.saturating_sub(line_start);
        let sel_end = range.end.min(line_end).saturating_sub(line_start);
        let overlaps = |span_start: usize, span_end: usize| {
            if sel_start == sel_end {
                sel_start >= span_start && sel_start <= span_end
            } else {
                span_start < sel_end && span_end > sel_start
            }
        };

        let mut active = Vec::new();
        let mut push_unique = |action: FormatMenuAction| {
            if !active.contains(&action) {
                active.push(action);
            }
        };
        for span in &decoration.inline_spans {
            let marker_len = match &span.kind {
                InlineKind::Bold => 2,
                InlineKind::Italic => 1,
                InlineKind::Strikethrough => 2,
                InlineKind::Underline => 2,
                InlineKind::InlineCode => 1,
                InlineKind::Link | InlineKind::Image => 0,
            };
            let full_start = span.range.start.saturating_sub(marker_len);
            let full_end = span.range.end.saturating_add(marker_len);
            if overlaps(full_start, full_end) {
                let action = match &span.kind {
                    InlineKind::Bold => Some(FormatMenuAction::Bold),
                    InlineKind::Italic => Some(FormatMenuAction::Italic),
                    InlineKind::Strikethrough => Some(FormatMenuAction::Strikethrough),
                    InlineKind::Underline => Some(FormatMenuAction::Underline),
                    InlineKind::InlineCode => Some(FormatMenuAction::InlineCode),
                    InlineKind::Link => Some(FormatMenuAction::Link),
                    InlineKind::Image => None,
                };
                if let Some(action) = action {
                    push_unique(action);
                }
            }
        }
        for span in &decoration.highlight_spans {
            if overlaps(span.start.saturating_sub(2), span.end.saturating_add(2)) {
                push_unique(FormatMenuAction::Highlight);
            }
        }
        for span in &decoration.superscript_spans {
            if overlaps(span.start.saturating_sub(1), span.end.saturating_add(1)) {
                push_unique(FormatMenuAction::Superscript);
            }
        }
        for span in &decoration.subscript_spans {
            if overlaps(span.start.saturating_sub(1), span.end.saturating_add(1)) {
                push_unique(FormatMenuAction::Subscript);
            }
        }
        for footnote in &decoration.footnote_references {
            if overlaps(footnote.full_range.start, footnote.full_range.end) {
                push_unique(FormatMenuAction::Footnote);
            }
        }
        active
    }
    pub(super) fn open_remote_create_menu(
        &mut self,
        parent: moeka_fs::path::ResourcePath,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.open_context_menu(
            ContextMenu {
                position,
                kind: ContextMenuKind::RemoteCreate {
                    parent,
                    generation: self.remote_generation,
                },
            },
            true,
            cx,
        );
    }

    fn file_tree_resource_menu_rows(
        &self,
        resource: moeka_fs::path::ResourcePath,
        is_dir: bool,
        is_root: bool,
        generation: u64,
    ) -> Vec<ResourceMenuRow> {
        use super::file_tree::ResourceMenuAction as Action;
        let remote = resource.filesystem != moeka_fs::path::FilesystemId::Local;
        let is_root = is_root
            || is_dir
                && (self
                    .workspaces
                    .iter()
                    .any(|root| moeka_fs::path::ResourcePath::local(root) == resource)
                    || self
                        .remote_workspace
                        .as_ref()
                        .is_some_and(|workspace| workspace.root == resource));
        let paths = self.resource_menu_paths(&resource, is_root);
        let count = paths.len();
        let star_paths = paths
            .iter()
            .filter(|path| *path == &resource || self.resource_is_known_file(path))
            .cloned()
            .collect::<Vec<_>>();
        let starred = star_paths.iter().all(|path| self.resource_is_starred(path));
        let clipboard = self
            .resource_clipboard_contents()
            .map(|clip| (clip.resources, clip.is_cut));
        let paste_count = clipboard.as_ref().map_or(0, |(paths, _)| paths.len());
        let markdown = resource
            .path
            .file_name()
            .is_some_and(|name| is_markdown_file(Path::new(&name.to_string())));
        super::file_tree::resource_menu_actions(
            is_root,
            is_dir,
            markdown,
            count,
            paste_count > 0,
            remote,
            self.resource_connection_available(&resource),
        )
        .into_iter()
        .map(|action| {
            if action == Action::Separator {
                return ResourceMenuRow {
                    entry: None,
                    label: String::new(),
                };
            }
            let key = match action {
                Action::NewFile => crate::i18n::TextKey::NewFile,
                Action::NewDirectory => crate::i18n::TextKey::MenuNewFolder,
                Action::Star => {
                    if starred {
                        crate::i18n::TextKey::Unstar
                    } else {
                        crate::i18n::TextKey::Star
                    }
                }
                Action::Rename => crate::i18n::TextKey::Rename,
                Action::Delete => crate::i18n::TextKey::Delete,
                Action::Cut => crate::i18n::TextKey::Cut,
                Action::Copy => crate::i18n::TextKey::Copy,
                Action::Paste => crate::i18n::TextKey::Paste,
                Action::CopyPath => crate::i18n::TextKey::CopyPath,
                Action::CopyRelativePath => crate::i18n::TextKey::CopyRelativePath,
                Action::Collapse => crate::i18n::TextKey::CollapseAllDirectories,
                Action::Expand => crate::i18n::TextKey::ExpandAllDirectories,
                Action::Reveal => crate::i18n::TextKey::RevealInFinder,
                Action::CloseWorkspace => crate::i18n::TextKey::CloseFolder,
                Action::Export => crate::i18n::TextKey::Export,
                _ => crate::i18n::TextKey::NewFile,
            };
            let label = match action {
                Action::Chat => crate::i18n::add_file_to_chat_label(self.ui_language).to_string(),
                Action::Search => {
                    crate::i18n::sidebar_action_label(self.ui_language, "search").to_string()
                }
                Action::Refresh => crate::i18n::remote_text(self.ui_language, "refresh"),
                Action::Disconnect => crate::i18n::remote_text(self.ui_language, "disconnect"),
                Action::Delete if count > 1 => {
                    crate::i18n::delete_items_label(self.ui_language, count)
                }
                Action::Star => self.sidebar_counted_label(self.t(key), star_paths.len()),
                Action::Cut | Action::Copy => self.sidebar_counted_label(self.t(key), count),
                Action::Paste => self.sidebar_counted_label(self.t(key), paste_count),
                _ => self.t(key).to_string(),
            };
            let action_paths = if action == Action::Star {
                star_paths.clone()
            } else {
                paths.clone()
            };
            ResourceMenuRow {
                entry: Some(ResourceMenuEntry {
                    action,
                    resource: resource.clone(),
                    paths: action_paths,
                    is_dir,
                    generation,
                    starred: action == Action::Star && starred,
                    clipboard: (action == Action::Paste)
                        .then(|| clipboard.clone())
                        .flatten(),
                    starred_workspace: None,
                }),
                label,
            }
        })
        .collect()
    }

    fn render_file_tree_resource_context_menu(
        &self,
        resource: moeka_fs::path::ResourcePath,
        is_dir: bool,
        is_root: bool,
        generation: u64,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        self.render_resource_menu_rows(
            self.file_tree_resource_menu_rows(resource, is_dir, is_root, generation),
            cx,
        )
    }

    fn render_resource_menu_rows(
        &self,
        rows: Vec<ResourceMenuRow>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        use super::file_tree::ResourceMenuAction as Action;
        rows.into_iter()
            .map(|row| {
                let Some(entry) = row.entry else {
                    return self.render_context_menu_separator();
                };
                if entry.action == Action::Export {
                    return self.render_format_submenu_trigger_item_with_resource(
                        &row.label,
                        ContextMenuKind::Export {
                            source: ExportMenuSource::Resource(entry.resource.clone()),
                        },
                        entry,
                        cx,
                    );
                }
                let behavior = MenuItemBehavior::Resource(entry.clone());
                self.render_context_menu_item_with_behavior(
                    &row.label,
                    matches!(entry.action, Action::Delete | Action::Disconnect),
                    behavior,
                    cx,
                    move |this, window, cx| {
                        if this.validate_resource_menu(&entry.resource, entry.generation, cx) {
                            this.activate_resource_menu_entry(&entry, window, cx);
                        }
                    },
                )
            })
            .collect()
    }

    pub(crate) fn open_format_context_menu(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.open_context_menu(
            ContextMenu {
                position,
                kind: ContextMenuKind::Format,
            },
            true,
            cx,
        );
    }

    fn screen_position_for_offset(&self, offset: usize) -> Point<Pixels> {
        let (line, col) = self.buffer.offset_to_line_col(offset);
        let origin_y: f32 = self.content_origin.y.into();
        // Top of the line's text content (after any block padding).
        let text_top = origin_y + self.text_y_offset_for_line(line) - self.scroll_offset;
        if let Some(Some(info)) = self.line_display_info.get(line) {
            let disp_col = helpers::buffer_to_display_offset(&info.buffer_to_display, col);
            let affinity = self
                .wrap_boundary_affinity
                .and_then(|current| (current.offset == offset).then_some(current.kind));
            let pos = Self::visual_position_for_wrapped_display(
                &info.wrapped_line,
                &info.display_text,
                disp_col,
                info.line_height,
                info.indent_px,
                &info.wrap_boundary_upstream_xs,
                affinity,
            )
            .unwrap_or_default();
            // Anchor to the cursor's visual row, including wrap affinity and block padding.
            return wrapped_menu_anchor(
                &info.wrapped_line,
                pos,
                info.line_height,
                info.content_x,
                text_top,
            );
        }
        gpui::point(
            px(self.last_content_left + col as f32 * self.base_font_size() * 0.6),
            px(text_top + self.visual_height_for_line(line)),
        )
    }

    pub(crate) fn cursor_screen_position(&self) -> Point<Pixels> {
        if self.table_cursor_cell().is_some()
            && let Some(geometry) = self.table_cursor_paint_bounds
            && geometry.offset == self.cursor.offset
        {
            return gpui::point(geometry.paint_bounds.left(), geometry.paint_bounds.bottom());
        }
        self.screen_position_for_offset(self.cursor.offset)
    }

    pub(crate) fn sync_table_input_menu_after_layout(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.layout_dirty
            || self.current_pane_id() != self.focused_pane_id
            || self.table_cursor_cell().is_none()
            || !self
                .table_cursor_paint_bounds
                .is_some_and(|geometry| geometry.offset == self.cursor.offset)
            || !self
                .context_menu
                .as_ref()
                .is_some_and(|menu| matches!(menu.kind, ContextMenuKind::WikiLink))
        {
            return;
        }
        let Some(start) = self.wiki_link_start else {
            return;
        };
        let Some(start_bounds) = self.table_row_bounds_for_offset(
            window,
            start,
            Some(WrapBoundaryAffinityKind::Downstream),
        ) else {
            return;
        };
        let Some(cursor_bounds) = self.table_row_bounds_for_offset(
            window,
            self.cursor.offset,
            self.wrap_boundary_affinity_for_offset(self.cursor.offset),
        ) else {
            return;
        };
        let position = gpui::point(start_bounds.left(), cursor_bounds.bottom());
        if let Some(menu) = self.context_menu.as_mut()
            && menu.position != position
        {
            menu.position = position;
            cx.notify();
        }
    }

    fn wiki_link_menu_position(&self, start: usize) -> Point<Pixels> {
        let start_position = self.screen_position_for_offset(start);
        let cursor_position = self.cursor_screen_position();
        gpui::point(start_position.x, cursor_position.y)
    }

    fn slash_menu_anchor_at(&self, offset: usize) -> SlashMenuAnchor {
        let row_height = self
            .visual_row_vertical_bounds_for_offset(offset)
            .map(|(top, bottom)| bottom - top)
            .unwrap_or_else(|| self.line_height_for_block(&BlockType::Normal));
        SlashMenuAnchor {
            position: self.screen_position_for_offset(offset),
            row_height,
            scroll_offset: self.scroll_offset,
        }
    }

    fn measured_slash_menu_anchor(&self) -> Option<SlashMenuAnchor> {
        Some(self.slash_menu_anchor_at(self.slash_menu_start?))
    }

    pub(crate) fn capture_slash_menu_anchor_before_edit(&mut self) {
        let (line, column) = self.buffer.offset_to_line_col(self.cursor.offset);
        let content = self.buffer.line_content(line);
        if self.slash_menu_start.is_none()
            && self.active_tab_uses_markdown_editor()
            && !self.embedded_editor
            && column == content.len()
            && content.trim().is_empty()
            && !self.offset_in_code_context(self.cursor.offset)
        {
            self.slash_menu_anchor = Some(self.slash_menu_anchor_at(self.cursor.offset));
        }
    }

    pub(super) fn sync_markdown_completion_after_edit(
        &mut self,
        new_text: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.active_tab_uses_markdown_editor() || self.embedded_editor {
            return;
        }
        if self.slash_menu_start.is_some() {
            self.update_slash_filter(cx);
        } else if self.wiki_link_start.is_some() {
            self.sync_wiki_link_menu(cx);
        } else if !self.has_extra_cursors()
            && self.table_source.is_none()
            && !self.offset_in_code_context(self.cursor.offset)
        {
            let offset = self.cursor.offset;
            if self.app_settings.auto_pairing
                && new_text == "["
                && self.buffer.text().get(offset.saturating_sub(2)..offset) == Some("[[")
            {
                let closer = input_ime::missing_wiki_link_closer(self.buffer.text(), offset);
                if !closer.is_empty() {
                    self.buffer.replace(offset..offset, closer);
                    self.reparse();
                    self.cursor.move_to(offset, &self.buffer);
                }
            }
            if self.maybe_open_wiki_link_menu_after_edit(cx) {
                return;
            }
            if new_text == "/" {
                let (line, col) = self.buffer.offset_to_line_col(self.cursor.offset);
                if input_ime::slash_menu_trigger(self.buffer.line_content(line), col, false) {
                    self.open_slash_menu(cx);
                }
            }
        }
    }

    /// Use the last measured row while an edit invalidates layout. Computing
    /// its position from temporary line-height estimates here moves the menu
    /// for one frame, before editor prepaint puts the row back in place.
    pub(super) fn slash_menu_position(&self) -> Option<Point<Pixels>> {
        let start = self.slash_menu_start?;
        Some(slash_menu_position_for_layout(
            self.layout_dirty,
            self.slash_menu_anchor,
            self.scroll_offset,
            || self.slash_menu_anchor_at(start).position,
        ))
    }

    pub(crate) fn sync_slash_menu_anchor_after_layout(&mut self, cx: &mut Context<Self>) {
        if self.current_pane_id() != self.focused_pane_id {
            return;
        }
        if let Some(anchor) = self.measured_slash_menu_anchor() {
            self.slash_menu_anchor = Some(anchor);
            if let Some(menu) = self.context_menu.as_mut()
                && matches!(menu.kind, ContextMenuKind::Format)
                && menu.position != anchor.position
            {
                menu.position = anchor.position;
                cx.notify();
            }
        }
    }

    pub(crate) fn open_slash_menu(&mut self, cx: &mut Context<Self>) {
        self.slash_menu_start = Some(self.cursor.offset - 1);
        if self.slash_menu_anchor.is_none() {
            self.slash_menu_anchor = self.measured_slash_menu_anchor();
        }
        self.slash_filter = String::new();
        self.menu_selected_index = 0;
        self.heading_submenu_open = false;
        let pos = self
            .slash_menu_position()
            .unwrap_or_else(|| self.cursor_screen_position());
        self.open_format_context_menu(pos, cx);
    }

    pub(crate) fn open_wiki_link_menu(&mut self, start: usize, cx: &mut Context<Self>) {
        self.wiki_link_start = Some(start);
        let query_end = self
            .wiki_link_query_end(start)
            .unwrap_or(self.cursor.offset);
        let query_start = start + 2;
        self.wiki_link_query = if query_start <= query_end && query_end <= self.buffer.len() {
            self.buffer.text()[query_start..query_end].to_string()
        } else {
            String::new()
        };
        self.wiki_link_search_results.clear();
        self.menu_selected_index = 0;
        let pos = self.wiki_link_menu_position(start);
        self.open_context_menu(
            ContextMenu {
                position: pos,
                kind: ContextMenuKind::WikiLink,
            },
            true,
            cx,
        );
        if self.wiki_link_query.trim().is_empty() {
            self.run_wiki_link_recent_search(cx);
        } else {
            self.run_wiki_link_search(cx);
        }
    }

    pub(crate) fn ensure_wiki_link_menu_for_cursor(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(target) = self.current_wiki_link_target() else {
            return false;
        };

        if self.wiki_link_start != Some(target.start)
            || !matches!(
                self.context_menu.as_ref().map(|menu| &menu.kind),
                Some(ContextMenuKind::WikiLink)
            )
        {
            self.open_wiki_link_menu(target.start, cx);
        }
        self.sync_wiki_link_menu(cx);
        true
    }

    pub(crate) fn maybe_open_wiki_link_menu_after_edit(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(target) = self.current_wiki_link_target() else {
            return false;
        };

        let query_start = target.start + 2;
        let query_end = target.end.saturating_sub(2);
        if self.cursor.offset < query_start || self.cursor.offset > query_end {
            return false;
        }

        if self.wiki_link_start != Some(target.start)
            || !matches!(
                self.context_menu.as_ref().map(|menu| &menu.kind),
                Some(ContextMenuKind::WikiLink)
            )
        {
            self.open_wiki_link_menu(target.start, cx);
            return true;
        }

        self.sync_wiki_link_menu(cx);
        true
    }

    pub(crate) fn update_slash_filter(&mut self, cx: &mut Context<Self>) {
        let Some(start) = self.slash_menu_start else {
            return;
        };
        let query = input_ime::slash_menu_query(
            self.buffer.text(),
            start,
            self.cursor.offset,
            self.active_tab_uses_markdown_editor() && !self.embedded_editor,
            self.offset_in_code_context(self.cursor.offset),
        );
        let Some(query) = query else {
            self.dismiss_slash_menu(cx);
            return;
        };
        self.slash_filter = query.to_string();
        self.menu_selected_index = 0;
        if self.slash_menu_matched_actions().is_empty() {
            // Keep the query alive so Backspace can reveal suggestions again.
            self.hide_slash_menu(cx);
            return;
        }
        let pos = self
            .slash_menu_position()
            .unwrap_or_else(|| self.cursor_screen_position());
        if let Some(menu) = &mut self.context_menu {
            menu.position = pos;
        } else {
            self.open_format_context_menu(pos, cx);
        }
        cx.notify();
    }

    pub(crate) fn dismiss_slash_menu(&mut self, cx: &mut Context<Self>) {
        self.slash_menu_start = None;
        self.slash_menu_anchor = None;
        self.slash_filter.clear();
        self.close_context_menu_immediately(cx);
        cx.notify();
    }

    /// Hide an empty result list without ending the slash query or touching text.
    fn hide_slash_menu(&mut self, cx: &mut Context<Self>) {
        self.context_menu_opacity_epoch += 1;
        self.context_menu_opacity_task = None;
        self.context_menu_opacity = 0.0;
        self.context_menu_opacity_target = 0.0;
        self.context_menu = None;
        self.context_submenu = None;
        self.format_context_menu_bounds.set(None);
        cx.notify();
    }

    pub(crate) fn update_wiki_link_query(&mut self, cx: &mut Context<Self>) {
        if let Some(start) = self.wiki_link_start {
            self.menu_selected_index = 0;
            let query_start = start + 2;
            let query_end = self
                .wiki_link_query_end(start)
                .unwrap_or(self.cursor.offset)
                .min(self.buffer.len())
                .max(query_start);
            let end = self.cursor.offset.clamp(query_start, query_end);
            if query_start <= end && end <= self.buffer.len() {
                let text = self.buffer.text();
                self.wiki_link_query = text[query_start..end].to_string();
            } else {
                self.wiki_link_query.clear();
            }

            let pos = self.wiki_link_menu_position(start);
            if let Some(menu) = &mut self.context_menu {
                menu.position = pos;
            }

            if self.wiki_link_query.trim().is_empty() {
                self.run_wiki_link_recent_search(cx);
            } else {
                self.run_wiki_link_search(cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn run_wiki_link_recent_search(&mut self, cx: &mut Context<Self>) {
        if self
            .active_tab_index()
            .is_some_and(|index| self.tabs[index].is_remote)
        {
            self.search_remote_wiki_links(cx);
            return;
        }
        self.wiki_link_recent_task = None;
        self.wiki_link_search_task = None;
        self.wiki_link_search_results.clear();

        let root = self.sidebar_root.clone();
        if root.as_os_str().is_empty() {
            self.wiki_link_recent_results.clear();
            cx.notify();
            return;
        }

        let requested_root = root.clone();
        let task = cx.spawn(async move |this, cx| {
            let results = crate::platform::fs_task::run(
                "search recent wiki links",
                root.clone(),
                move || {
                    moeka_fs::local::native::read_dir(&root)?;
                    Ok(crate::editor::quick_open::collect_wiki_link_recent_files(
                        &root, 10,
                    ))
                },
            )
            .await;

            this.update(cx, |this, cx| {
                if this.sidebar_root != requested_root || !this.wiki_link_query.trim().is_empty() {
                    return;
                }
                match results {
                    Ok(results) => this.wiki_link_recent_results = results,
                    Err(error) => {
                        this.wiki_link_recent_results.clear();
                        this.notify_diagnostic(error, cx);
                    }
                }
                this.wiki_link_recent_task = None;
                cx.notify();
            })
            .ok();
        });
        self.wiki_link_recent_task = Some(task);
    }

    pub(crate) fn run_wiki_link_search(&mut self, cx: &mut Context<Self>) {
        if self
            .active_tab_index()
            .is_some_and(|index| self.tabs[index].is_remote)
        {
            self.search_remote_wiki_links(cx);
            return;
        }
        // Keep the previous query's results visible while the new search runs;
        // replacing `wiki_link_search_task` cancels the stale task, so results
        // can only be written by the latest query. This avoids the per-keystroke
        // results -> "Searching" -> results flicker.
        self.wiki_link_search_task = None;
        self.wiki_link_recent_task = None;

        let root = self.sidebar_root.clone();
        let query = self.wiki_link_query.clone();
        if root.as_os_str().is_empty() || query.trim().is_empty() {
            self.wiki_link_search_results.clear();
            cx.notify();
            return;
        }

        let requested_root = root.clone();
        let requested_query = query.clone();
        let task = cx.spawn(async move |this, cx| {
            let results =
                crate::platform::fs_task::run("search wiki links", root.clone(), move || {
                    moeka_fs::local::native::read_dir(&root)?;
                    Ok(crate::editor::quick_open::collect_wiki_link_search_results(
                        &root, &query, 10,
                    ))
                })
                .await;

            this.update(cx, |this, cx| {
                if this.sidebar_root != requested_root || this.wiki_link_query != requested_query {
                    return;
                }
                match results {
                    Ok(results) => this.wiki_link_search_results = results,
                    Err(error) => {
                        this.wiki_link_search_results.clear();
                        this.notify_diagnostic(error, cx);
                    }
                }
                this.wiki_link_search_task = None;
                cx.notify();
            })
            .ok();
        });
        self.wiki_link_search_task = Some(task);
    }

    pub(crate) fn open_tab_context_menu(
        &mut self,
        tab_id: String,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.open_context_menu(
            ContextMenu {
                position,
                kind: ContextMenuKind::Tab { tab_id },
            },
            true,
            cx,
        );
    }

    pub(crate) fn open_terminal_context_menu(
        &mut self,
        tab_id: String,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.open_context_menu(
            ContextMenu {
                position,
                kind: ContextMenuKind::Terminal { tab_id },
            },
            true,
            cx,
        );
    }

    pub(crate) fn open_terminal_tab_create_context_menu(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if !crate::platform::capabilities::CHILD_PROCESSES {
            return;
        }

        if self
            .context_menu
            .as_ref()
            .is_some_and(|menu| menu.kind == ContextMenuKind::TerminalTabCreate)
        {
            self.close_context_menu(cx);
            return;
        }

        self.open_context_menu(
            ContextMenu {
                position,
                kind: ContextMenuKind::TerminalTabCreate,
            },
            true,
            cx,
        );
    }

    pub(crate) fn close_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.context_menu_pane_target.take().is_some() {
            cx.notify();
        }
        if self.context_menu.is_none() {
            self.finish_close_context_menu(cx);
            self.context_menu_opacity = 0.0;
            self.context_menu_opacity_target = 0.0;
            self.restore_context_menu_focus_later(cx);
            return;
        }
        self.animate_context_menu_opacity(0.0, true, cx);
        self.restore_context_menu_focus_later(cx);
    }

    /// Dismisses without the fade-out. The slash menu must use this: during a
    /// fade the menu is still mounted but `slash_menu_start` is already cleared,
    /// so it would repaint as the full format menu.
    pub(crate) fn close_context_menu_immediately(&mut self, cx: &mut Context<Self>) {
        self.context_menu_opacity_epoch += 1;
        self.context_menu_opacity_task = None;
        self.context_menu_opacity = 0.0;
        self.context_menu_opacity_target = 0.0;
        self.finish_close_context_menu(cx);
        self.restore_context_menu_focus_later(cx);
    }

    pub(crate) fn sync_wiki_link_menu(&mut self, cx: &mut Context<Self>) {
        let Some(start) = self.wiki_link_start else {
            return;
        };
        let Some(query_end) = self.wiki_link_query_end(start) else {
            self.close_context_menu(cx);
            return;
        };
        let full_end = query_end + 2;
        let query_start = start + 2;
        if self.cursor.offset < start || self.cursor.offset > full_end {
            self.close_context_menu(cx);
            return;
        }
        if self.cursor.offset < query_start {
            self.menu_selected_index = 0;
            let pos = self.wiki_link_menu_position(start);
            if let Some(menu) = &mut self.context_menu {
                menu.position = pos;
            }
            cx.notify();
            return;
        }
        self.update_wiki_link_query(cx);
    }

    pub(crate) fn confirm_wiki_link_selection(&mut self, cx: &mut Context<Self>) {
        let Some(start) = self.wiki_link_start else {
            return;
        };
        let Some(query_end) = self.wiki_link_query_end(start) else {
            self.close_context_menu(cx);
            return;
        };
        if self
            .active_tab_index()
            .is_some_and(|index| self.tabs[index].is_remote)
        {
            let source = self.active_tab_index().and_then(|index| {
                let tab = &self.tabs[index];
                let workspace = self.remote_workspace.as_ref()?;
                let source = super::remote::remote_link_source(
                    tab.remote.as_ref()?,
                    tab.remote_binding_lost,
                    &workspace.destination,
                    &workspace.root,
                )?;
                (source.filesystem == *workspace.filesystem.identity()).then_some(source)
            });
            let target = source.as_ref().and_then(|source| {
                self.remote_wiki_link_results
                    .get(self.menu_selected_index)
                    .and_then(|target| super::remote::remote_relative_link(source, target))
            });
            let Some(target) = target else {
                self.notify_error(
                    crate::i18n::remote_text(self.ui_language, "remote_binding_lost"),
                    cx,
                );
                return;
            };
            self.checkpoint();
            self.buffer.replace(start + 2..query_end, &target);
            self.cursor.move_to(start + 2 + target.len(), &self.buffer);
            self.reparse();
            self.close_context_menu(cx);
            self.scroll_to_cursor();
            self.pause_blinking(cx);
            return;
        }
        let Some(path) = self.selected_wiki_link_path() else {
            return;
        };
        let pane_id = self.current_pane_id();
        let tab_id = self.active_tab_id.clone();
        let source_mode = self.source_mode;
        let query = self.buffer.text_for_range(start + 2..query_end).to_string();
        let root = self.sidebar_root.clone();
        let source = self
            .current_file_path
            .clone()
            .unwrap_or_else(|| root.join(".untitled.md"));
        let mut policy = self.app_settings.workspace_link_policy();
        policy.link_syntax = super::attachments::AttachmentLinkSyntax::WikiLink;
        cx.spawn(async move |this, cx| {
            let target: anyhow::Result<String> = crate::platform::fs_task::run_anyhow(
                "resolve wiki link target",
                root.clone(),
                move || {
                    moeka_fs::local::native::read_dir(&root)?;
                    let index =
                        if policy.path_style == super::attachments::AttachmentPathStyle::Shortest {
                            Some(super::attachments::WorkspaceLinkIndex::build(&root))
                        } else {
                            None
                        };
                    policy.target_for(&root, &source, &path, index.as_ref())
                },
            )
            .await;
            this.update(cx, |editor, cx| {
                editor.with_pane_if_alive(pane_id, |editor| {
                    if editor.active_tab_id != tab_id
                        || editor.source_mode != source_mode
                        || editor.active_tab_is_read_only()
                        || editor.wiki_link_start != Some(start)
                        || editor.wiki_link_query_end(start) != Some(query_end)
                        || editor.buffer.text_for_range(start + 2..query_end) != query
                    {
                        return;
                    }
                    let target = match target {
                        Ok(target) => target,
                        Err(error) => {
                            editor.notify_diagnostic(error, cx);
                            return;
                        }
                    };
                    let replace_start = start + 2;
                    editor.checkpoint();
                    editor.buffer.replace(replace_start..query_end, &target);
                    editor
                        .cursor
                        .move_to(replace_start + target.len(), &editor.buffer);
                    editor.reparse();
                    editor.close_context_menu(cx);
                    editor.scroll_to_cursor();
                    editor.pause_blinking(cx);
                });
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn execute_format_menu_action(
        &mut self,
        action: FormatMenuAction,
        cx: &mut Context<Self>,
    ) {
        if self.line_diff_selection.is_some() {
            if action == FormatMenuAction::Copy {
                self.copy_line_diff_selection_to_clipboard(cx);
            }
            self.close_context_menu(cx);
            return;
        }
        if let Some(line) = self.line_format_toolbar_line
            && line < self.buffer.line_count()
        {
            let line_start = self.buffer.line_start(line);
            let line_end = self.buffer.line_end(line);
            let block_action = matches!(
                action,
                FormatMenuAction::Heading1
                    | FormatMenuAction::Heading2
                    | FormatMenuAction::Heading3
                    | FormatMenuAction::Heading4
                    | FormatMenuAction::Heading5
                    | FormatMenuAction::Heading6
                    | FormatMenuAction::Paragraph
                    | FormatMenuAction::Todo
                    | FormatMenuAction::UnorderedList
                    | FormatMenuAction::OrderedList
                    | FormatMenuAction::HorizontalRule
                    | FormatMenuAction::CodeBlock
                    | FormatMenuAction::Quote
                    | FormatMenuAction::Table
                    | FormatMenuAction::Image
                    | FormatMenuAction::CalloutTip
            );
            let cell_list_action = matches!(
                action,
                FormatMenuAction::Todo
                    | FormatMenuAction::UnorderedList
                    | FormatMenuAction::OrderedList
            ) && self.table_cursor_cell_range().is_some();
            if !cell_list_action {
                if block_action {
                    self.cursor.move_to(line_end, &self.buffer);
                } else {
                    self.cursor.anchor = line_start;
                    self.cursor.offset = line_end;
                }
            }
            self.reset_cursor_visual_targeting();
        }
        self.execute_format_menu_action_inner(action, cx);
    }

    fn execute_format_menu_action_inner(
        &mut self,
        action: FormatMenuAction,
        cx: &mut Context<Self>,
    ) {
        if self.active_tab_is_read_only() {
            if action == FormatMenuAction::Copy {
                self.copy_selection_to_clipboard(cx);
            }
            self.close_context_menu(cx);
            return;
        }
        if !matches!(
            action,
            FormatMenuAction::Cut | FormatMenuAction::Copy | FormatMenuAction::Paste
        ) && (!self.active_tab_uses_markdown_editor() || !self.begin_content_edit(cx))
        {
            self.close_context_menu(cx);
            return;
        }
        if !matches!(
            action,
            FormatMenuAction::Cut | FormatMenuAction::Copy | FormatMenuAction::Paste
        ) {
            self.prepare_markdown_format_context();
            self.checkpoint();
        }
        if let Some(start) = self.slash_menu_start.take() {
            let end = self.cursor.offset;
            if end > start {
                self.buffer.replace(start..end, "");
                self.cursor.move_to(start, &self.buffer);
                self.reparse();
            }
            self.slash_filter.clear();
            self.close_context_menu_immediately(cx);
        }
        self.close_context_menu(cx);
        self.apply_format_menu_action(action, cx);
        if action == FormatMenuAction::WikiLink
            || action == FormatMenuAction::Link && self.app_settings.link_syntax == "wikilink"
        {
            self.ensure_wiki_link_menu_for_cursor(cx);
        } else {
            self.close_context_menu(cx);
        }
        self.pause_blinking(cx);
    }

    fn apply_reference_format(&mut self, action: FormatMenuAction) {
        let date = if action == FormatMenuAction::DateTime {
            chrono::Local::now()
                .format(self.app_settings.date_time_format())
                .to_string()
        } else {
            String::new()
        };
        let plans: Vec<_> = super::source_input::normalize_targets(
            self.cursor_states_with_primary_flag(),
            &self.buffer,
        )
        .into_iter()
        .map(|(cursor, primary)| (self.reference_format_plan(action, cursor, &date), primary))
        .collect();
        if !super::source_edit::validate(&self.buffer, &plans) {
            log_error!("Cannot apply conflicting Markdown reference ranges");
            return;
        }
        self.apply_source_plans(plans);
        self.reparse();
        self.scroll_to_cursor();
    }

    fn reference_format_plan(
        &self,
        action: FormatMenuAction,
        cursor: crate::cursor::Cursor,
        date: &str,
    ) -> super::source_edit::SourceCursorEdit {
        let range = cursor.selection_range();
        let selected = self.buffer.text_for_range(range.clone());
        let (line, col) = self.buffer.offset_to_line_col(cursor.offset);
        let line_start = self.buffer.line_start(line);
        let content = self.buffer.line_content(line);
        let action = if action == FormatMenuAction::Link
            && self.app_settings.link_syntax == "wikilink"
            && markdown_link_ranges(content, col).is_none()
            && !["https://", "http://", "mailto:"]
                .iter()
                .any(|prefix| selected.trim().starts_with(prefix))
        {
            FormatMenuAction::WikiLink
        } else {
            action
        };
        let decoration = self.markdown_edit_decoration(line);
        let wiki = decoration.as_ref().and_then(|decoration| {
            decoration
                .wiki_links
                .iter()
                .find(|link| (link.full_range.start..=link.full_range.end).contains(&col))
        });
        let unwrap = match action {
            FormatMenuAction::Link => {
                markdown_link_ranges(content, col).map(|(full, desc, _)| (full, desc))
            }
            FormatMenuAction::WikiLink => wiki.map(|wiki| {
                (
                    wiki.full_range.clone(),
                    wiki.full_range.start + 2..wiki.full_range.end - 2,
                )
            }),
            FormatMenuAction::Image
                if self.app_settings.link_syntax == "wikilink"
                    && wiki.is_some_and(|wiki| {
                        wiki.full_range.start > 0
                            && content.as_bytes()[wiki.full_range.start - 1] == b'!'
                    }) =>
            {
                wiki.map(|wiki| {
                    (
                        wiki.full_range.start - 1..wiki.full_range.end,
                        wiki.full_range.start + 2..wiki.full_range.end - 2,
                    )
                })
            }
            FormatMenuAction::Image => image_markdown_ranges(content)
                .filter(|(full, _, _)| (full.start..=full.end).contains(&col))
                .map(|(full, desc, _)| (full, desc)),
            FormatMenuAction::Footnote => decoration.as_ref().and_then(|decoration| {
                decoration
                    .footnote_references
                    .iter()
                    .find(|reference| {
                        (reference.full_range.start..=reference.full_range.end).contains(&col)
                    })
                    .map(|reference| {
                        (
                            reference.full_range.clone(),
                            reference.full_range.start + 2..reference.full_range.end - 1,
                        )
                    })
            }),
            _ => None,
        };
        if let Some((full, keep)) = unwrap {
            let text = content[keep].to_string();
            let start = line_start + full.start;
            let end = start + text.len();
            return super::source_edit::SourceCursorEdit {
                range: start..line_start + full.end,
                text,
                cursor: crate::cursor::Cursor {
                    offset: if cursor.offset < cursor.anchor {
                        start
                    } else {
                        end
                    },
                    anchor: if cursor.offset < cursor.anchor {
                        end
                    } else {
                        start
                    },
                },
            };
        }
        let start = range.start;
        let (text, anchor, offset) = match action {
            FormatMenuAction::Link
                if ["https://", "http://", "mailto:"]
                    .iter()
                    .any(|prefix| selected.trim().starts_with(prefix)) =>
            {
                let text = format!("[{selected}]({selected})");
                let end = start + text.len();
                (text, end, end)
            }
            FormatMenuAction::Link | FormatMenuAction::Image
                if action == FormatMenuAction::Link
                    || self.app_settings.link_syntax != "wikilink" =>
            {
                let (prefix, suffix, placeholder) = if action == FormatMenuAction::Link {
                    ("[", "](https://)", "title")
                } else {
                    ("![", "](image.png)", "alt")
                };
                let desc = if selected.is_empty() {
                    placeholder
                } else {
                    selected
                };
                let desc_end = start + prefix.len() + desc.len();
                (
                    format!("{prefix}{desc}{suffix}"),
                    desc_end + 2,
                    desc_end + suffix.len() - 1,
                )
            }
            FormatMenuAction::WikiLink => {
                let offset = start + 2 + selected.len();
                (format!("[[{selected}]]"), offset, offset)
            }
            FormatMenuAction::Image => {
                let target = if selected.is_empty() {
                    "image.png"
                } else {
                    selected
                };
                (
                    format!("![[{target}]]"),
                    start + 3,
                    start + 3 + target.len(),
                )
            }
            FormatMenuAction::Footnote => {
                let label = if selected.is_empty() {
                    "note"
                } else {
                    selected
                };
                let text = format!("[^{label}]");
                if selected.is_empty() {
                    (text, start + 2, start + 2 + label.len())
                } else {
                    let end = start + text.len();
                    (text, end, end)
                }
            }
            FormatMenuAction::Table => {
                let column = self.message(crate::i18n::MessageKey::TableColumn);
                let cell = self.message(crate::i18n::MessageKey::TableCell);
                let text = format!(
                    "| {column}1 | {column}2 |\n| --- | --- |\n| {cell}1 | {cell}2 |\n| {cell}3 | {cell}4 |"
                );
                (text, start + 2, start + 2 + column.len() + 1)
            }
            FormatMenuAction::DateTime => {
                (date.to_string(), start + date.len(), start + date.len())
            }
            _ => unreachable!("not a Markdown reference insertion action"),
        };
        super::source_edit::SourceCursorEdit {
            range,
            text,
            cursor: crate::cursor::Cursor { offset, anchor },
        }
    }

    fn apply_format_menu_action(&mut self, action: FormatMenuAction, cx: &mut Context<Self>) {
        match action {
            FormatMenuAction::Cut => self.cut_selection_to_clipboard(cx),
            FormatMenuAction::Copy => self.copy_selection_to_clipboard(cx),
            FormatMenuAction::Paste => self.paste_from_clipboard(cx),
            FormatMenuAction::Heading1 => {
                self.apply_heading(1);
            }
            FormatMenuAction::Heading2 => {
                self.apply_heading(2);
            }
            FormatMenuAction::Heading3 => {
                self.apply_heading(3);
            }
            FormatMenuAction::Heading4 => {
                self.apply_heading(4);
            }
            FormatMenuAction::Heading5 => {
                self.apply_heading(5);
            }
            FormatMenuAction::Heading6 => {
                self.apply_heading(6);
            }
            FormatMenuAction::Paragraph => {
                self.apply_heading(0);
            }
            FormatMenuAction::Bold => {
                self.apply_wrap("**", "**");
            }
            FormatMenuAction::Italic => {
                self.apply_wrap("*", "*");
            }
            FormatMenuAction::Strikethrough => {
                self.apply_wrap("~~", "~~");
            }
            FormatMenuAction::Underline => {
                self.apply_wrap("++", "++");
            }
            FormatMenuAction::InlineCode => {
                self.apply_wrap("`", "`");
            }
            FormatMenuAction::Highlight => {
                self.apply_wrap("==", "==");
            }
            FormatMenuAction::CodeBlock => {
                self.toggle_code_block_format();
            }
            FormatMenuAction::HorizontalRule => {
                self.toggle_horizontal_rule_at_cursor();
            }
            FormatMenuAction::Quote => {
                self.toggle_current_line_prefix("> ");
            }
            FormatMenuAction::UnorderedList => {
                self.toggle_current_line_prefix("- ");
            }
            FormatMenuAction::OrderedList => {
                self.toggle_current_line_prefix("1. ");
                self.normalize_ordered_lists_near_all_cursors(true);
                self.reparse();
            }
            FormatMenuAction::Todo => {
                self.toggle_current_line_prefix("- [ ] ");
            }
            FormatMenuAction::Link
            | FormatMenuAction::WikiLink
            | FormatMenuAction::Image
            | FormatMenuAction::Table
            | FormatMenuAction::DateTime
            | FormatMenuAction::Footnote => self.apply_reference_format(action),
            FormatMenuAction::Superscript => {
                self.apply_wrap("^", "^");
            }
            FormatMenuAction::Subscript => {
                self.apply_wrap("~", "~");
            }
            FormatMenuAction::CalloutTip => {
                self.toggle_current_line_prefix("> [!TIP] ");
            }
            FormatMenuAction::EditImageDescription => {
                if let Some(target) = self.current_image_menu_target() {
                    self.set_selection_range(target.desc_range);
                }
            }
            FormatMenuAction::EditImageUrl => {
                if let Some(target) = self.current_image_menu_target() {
                    self.set_selection_range(target.url_range);
                }
            }
            FormatMenuAction::DeleteImage => {
                if let Some(target) = self.current_image_menu_target() {
                    self.buffer.replace(target.full_range.clone(), "");
                    self.cursor.move_to(target.full_range.start, &self.buffer);
                    self.reparse();
                    self.scroll_to_cursor();
                }
            }
            FormatMenuAction::SelectImageFile => {
                self.pick_image_for_current_markdown_image(cx);
            }
        }
    }

    fn slash_menu_items(&self) -> Vec<SlashMenuItem> {
        vec![
            SlashMenuItem {
                label: self.format_action_label(FormatMenuAction::Todo),
                filter_text: "todo task checkbox",
                icon: Some(FMT_TODO_SVG),
                shortcut: Some(crate::editor::shortcut::hint("secondary-alt-enter")),
                action: FormatMenuAction::Todo,
            },
            SlashMenuItem {
                label: self.format_action_label(FormatMenuAction::CodeBlock),
                filter_text: "code block",
                icon: Some(FMT_CODE_SVG),
                shortcut: Some(crate::editor::shortcut::hint("secondary-alt-c")),
                action: FormatMenuAction::CodeBlock,
            },
            SlashMenuItem {
                label: self.format_action_label(FormatMenuAction::Table),
                filter_text: "table grid 2x2",
                icon: Some(FMT_TABLE_SVG),
                shortcut: Some(crate::editor::shortcut::hint("secondary-alt-t")),
                action: FormatMenuAction::Table,
            },
            SlashMenuItem {
                label: self.format_action_label(FormatMenuAction::Link),
                filter_text: "link url",
                icon: Some(FMT_LINK_SVG),
                shortcut: Some(crate::editor::shortcut::hint("secondary-k")),
                action: FormatMenuAction::Link,
            },
            SlashMenuItem {
                label: self.format_action_label(FormatMenuAction::DateTime),
                filter_text: "date time now today timestamp calendar",
                icon: Some(FMT_DATE_TIME_SVG),
                shortcut: Some("now".into()),
                action: FormatMenuAction::DateTime,
            },
            SlashMenuItem {
                label: self.format_action_label(FormatMenuAction::CalloutTip),
                filter_text: "tip callout alert admonition quote",
                icon: Some(FMT_CALLOUT_TIP_SVG),
                shortcut: Some("> [!TIP]".into()),
                action: FormatMenuAction::CalloutTip,
            },
            SlashMenuItem {
                label: self.format_action_label(FormatMenuAction::WikiLink),
                filter_text: "wiki link backlink bidirectional",
                icon: Some(FMT_WIKI_LINK_SVG),
                shortcut: Some("[[".into()),
                action: FormatMenuAction::WikiLink,
            },
            SlashMenuItem {
                label: self.format_action_label(FormatMenuAction::Image),
                filter_text: "image photo",
                icon: Some(FMT_IMAGE_SVG),
                shortcut: None,
                action: FormatMenuAction::Image,
            },
        ]
    }

    fn slash_menu_matched_items(&self) -> Vec<SlashMenuItem> {
        let filter = self.slash_filter.to_lowercase();
        self.slash_menu_items()
            .into_iter()
            .filter(|item| slash_menu_item_matches(item, &filter))
            .collect()
    }

    pub(crate) fn slash_menu_matched_actions(&self) -> Vec<FormatMenuAction> {
        self.slash_menu_matched_items()
            .into_iter()
            .map(|item| item.action)
            .collect()
    }

    pub(crate) fn execute_slash_menu_selected(&mut self, cx: &mut Context<Self>) {
        let actions = self.slash_menu_matched_actions();
        let index = self
            .menu_selected_index
            .min(actions.len().saturating_sub(1));
        if let Some(&action) = actions.get(index) {
            self.execute_format_menu_action(action, cx);
        }
    }

    // ── Context menu rendering ──────────────────────────────────────

    fn render_context_menu_pane_item(
        &self,
        label: &str,
        target: (PaneId, Option<SplitDirection>),
        item: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(SharedString::from(format!("pane-menu-target-{label}")))
            .w_full()
            .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                let next = if *hovering {
                    Some(target)
                } else if this.context_menu_pane_target == Some(target) {
                    None
                } else {
                    this.context_menu_pane_target
                };
                if this.context_menu_pane_target != next {
                    this.context_menu_pane_target = next;
                    cx.notify();
                }
            }))
            .child(item)
            .into_any_element()
    }

    fn render_chat_attachment_item(
        &self,
        path: Option<PathBuf>,
        selection: Option<std::ops::Range<usize>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = if selection.is_some() {
            crate::i18n::add_selection_to_chat_label(self.ui_language)
        } else {
            crate::i18n::add_file_to_chat_label(self.ui_language)
        };
        let icon = if selection.is_some() {
            CHAT_SVG_PATH
        } else {
            MENU_AT_SVG_PATH
        };
        if let Some(path) = path {
            let source_tab = self.active_tab_id.clone();
            return self.render_format_context_menu_item_with_hover_behavior(
                label,
                Some(icon),
                None,
                false,
                false,
                FormatMenuHoverBehavior::ClearSubmenu,
                cx,
                move |this, _, cx| {
                    this.close_context_menu(cx);
                    if let Some(range) = &selection {
                        if this.active_tab_id != source_tab {
                            this.notify_error(
                                this.message(crate::i18n::MessageKey::ChatSourceChanged),
                                cx,
                            );
                            return;
                        }
                        this.add_selection_to_chat(&path, range.clone(), cx);
                    } else {
                        this.add_path_to_chat(&path, cx);
                    }
                },
            );
        }
        self.count_generic_menu_row();
        let row = crate::ui::list::list_item(
            self.styles.menu_item(false),
            crate::style::ControlState {
                disabled: true,
                ..Default::default()
            },
            self.ui_scale,
        )
        .id(SharedString::from(format!("chat-save-required-{label}")))
        .child(crate::ui::decoration::icon(
            crate::style::IconStyle::new(
                self.scaled(self.styles.context_menu.menu_format_icon_size_px),
                self.styles.context_menu.menu_format_icon_color,
            ),
            icon,
        ))
        .child(label);
        super::tooltip::with_tooltip(
            row,
            cx.entity(),
            crate::i18n::chat_save_required_label(self.ui_language),
            None::<SharedString>,
        )
    }

    fn render_context_menu_item(
        &self,
        label: &str,
        is_destructive: bool,
        cx: &mut Context<Self>,
        handler: impl Fn(&mut Self, &mut gpui::Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        self.render_context_menu_item_with_behavior(
            label,
            is_destructive,
            MenuItemBehavior::DismissExport,
            cx,
            handler,
        )
    }

    fn render_context_menu_item_with_behavior(
        &self,
        label: &str,
        is_destructive: bool,
        behavior: MenuItemBehavior,
        cx: &mut Context<Self>,
        handler: impl Fn(&mut Self, &mut gpui::Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        if let Some(icon_path) = self.context_menu_icon_path(label) {
            return self.render_context_menu_item_with_icon_behavior(
                label,
                icon_path,
                is_destructive,
                behavior,
                cx,
                handler,
            );
        }
        let ms = &self.styles.context_menu;
        let icon_styles = &self.styles.context_menu;
        let item_id = SharedString::from(format!("menu-item-{}", label));
        let debug_id = item_id.clone();
        let (icon_col_w, _gap) = menu_icon_column_metrics(
            ms.menu_format_icon_size_px,
            icon_styles.menu_item_check_size_px,
            icon_styles.menu_item_action_gap_px,
        );
        let icon_col_w = self.scaled(icon_col_w);
        let handler = self.shared_menu_handler(handler);
        let keyboard_handler = handler.clone();
        let item = crate::ui::list::list_item(
            self.styles.menu_item(is_destructive),
            crate::style::ControlState {
                selected: self.menu_item_selected(&behavior),
                ..Default::default()
            },
            self.ui_scale,
        )
        .id(item_id)
        .debug_selector(move || debug_id.to_string())
        .on_hover(cx.listener(move |this, hovered, _, cx| {
            if *hovered {
                this.select_menu_item(&behavior, cx);
            }
        }))
        .child(
            div()
                .w(px(icon_col_w))
                .h(px(icon_col_w))
                .flex()
                .flex_none()
                .items_center()
                .justify_center(),
        )
        .child(label.to_string())
        .on_mouse_move(cx.listener(|this, _, _, cx| {
            this.dismiss_export_submenu(cx);
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                this.suppress_editor_mouse_up_for_current_menu_event(cx);
                this.close_context_menu(cx);
                handler(this, window, cx);
            }),
        )
        .into_any_element();
        self.register_generic_menu_item(
            item,
            GenericMenuAction::Activate(Rc::new(move |this, window, cx| {
                this.close_context_menu(cx);
                keyboard_handler(this, window, cx);
            })),
            cx,
        )
    }

    fn render_context_menu_item_with_icon(
        &self,
        label: &str,
        icon_path: &'static str,
        is_destructive: bool,
        cx: &mut Context<Self>,
        handler: impl Fn(&mut Self, &mut gpui::Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        self.render_context_menu_item_with_icon_behavior(
            label,
            icon_path,
            is_destructive,
            MenuItemBehavior::DismissExport,
            cx,
            handler,
        )
    }

    fn render_context_menu_item_with_icon_behavior(
        &self,
        label: &str,
        icon_path: &'static str,
        is_destructive: bool,
        behavior: MenuItemBehavior,
        cx: &mut Context<Self>,
        handler: impl Fn(&mut Self, &mut gpui::Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let dismiss_export_submenu = !matches!(
            &behavior,
            MenuItemBehavior::PreserveExport | MenuItemBehavior::ResourceExport(_)
        );
        let multiline_label = label.contains('\n');
        let ms = &self.styles.context_menu;
        let icon_styles = &self.styles.context_menu;
        let item_id = SharedString::from(format!("menu-item-{}", label));
        let (icon_col_w, _gap) = menu_icon_column_metrics(
            ms.menu_format_icon_size_px,
            icon_styles.menu_item_check_size_px,
            icon_styles.menu_item_action_gap_px,
        );
        let icon_size = self.scaled(ms.menu_format_icon_size_px);
        let icon_col_w = self.scaled(icon_col_w);
        let debug_id = item_id.clone();
        let mut item_style = self.styles.menu_item(is_destructive);
        if multiline_label {
            item_style.control.height_px *= 1.5;
        }
        let handler = self.shared_menu_handler(handler);
        let keyboard_handler = handler.clone();
        let item = crate::ui::list::list_item(
            item_style,
            crate::style::ControlState {
                selected: self.menu_item_selected(&behavior),
                ..Default::default()
            },
            self.ui_scale,
        )
        .when(multiline_label, |item| {
            item.h_auto()
                .min_h(px(self.scaled(item_style.control.height_px)))
        })
        .id(item_id)
        .child(
            div()
                .w(px(icon_col_w))
                .h(px(icon_col_w))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .child(
                    svg()
                        .path(icon_path)
                        .size(px(icon_size))
                        .text_color(icon_styles.menu_item_action_icon_color),
                ),
        )
        .debug_selector(move || debug_id.to_string())
        .on_hover(cx.listener(move |this, hovered, _, cx| {
            if *hovered {
                this.select_menu_item(&behavior, cx);
            }
        }))
        .child(if multiline_label {
            div()
                .min_w(px(0.0))
                .flex_1()
                .whitespace_normal()
                .line_height(px(self.scaled(item_style.control.font_size_px * 1.2)))
                .child(label.to_string())
                .into_any_element()
        } else {
            label.to_string().into_any_element()
        })
        .when(dismiss_export_submenu, |this| {
            this.on_mouse_move(cx.listener(|this, _, _, cx| {
                this.dismiss_export_submenu(cx);
                if this.table_adjustment_menu.popup_table.take().is_some() {
                    this.table_size_hover = None;
                    cx.notify();
                }
            }))
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                this.suppress_editor_mouse_up_for_current_menu_event(cx);
                this.close_context_menu(cx);
                handler(this, window, cx);
            }),
        )
        .into_any_element();
        self.register_generic_menu_item(
            item,
            GenericMenuAction::Activate(Rc::new(move |this, window, cx| {
                this.close_context_menu(cx);
                keyboard_handler(this, window, cx);
            })),
            cx,
        )
    }

    fn dismiss_export_submenu(&mut self, cx: &mut Context<Self>) {
        if matches!(self.context_submenu, Some(ContextMenuKind::Export { .. })) {
            self.context_submenu = None;
            self.context_submenu_aim = None;
            self.context_submenu_hovered = false;
            self.resource_export_selected = None;
            cx.notify();
        }
    }

    fn render_context_menu_choice_item(
        &self,
        label: &str,
        is_active: bool,
        workspace_index: usize,
        cx: &mut Context<Self>,
        handler: impl Fn(&mut Self, &mut gpui::Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let icon_styles = &self.styles.context_menu;
        let icon_size = self.scaled(icon_styles.menu_item_check_size_px);
        let item_id = SharedString::from(format!("menu-item-{label}"));
        let debug_id = item_id.clone();
        crate::ui::list::list_item(
            self.styles.menu_item(false),
            crate::style::ControlState {
                selected: self.workspace_menu_selected == Some(workspace_index),
                ..Default::default()
            },
            self.ui_scale,
        )
        .id(item_id)
        .debug_selector(move || debug_id.to_string())
        .on_hover(cx.listener(move |this, hovered, _, cx| {
            if *hovered {
                this.select_menu_item(&MenuItemBehavior::Workspace(workspace_index), cx);
            }
        }))
        .child(
            div()
                .w(px(icon_size))
                .h(px(icon_size))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .when(is_active, |this| {
                    this.child(
                        svg()
                            .path(CHECK_SVG_PATH)
                            .size(px(icon_size))
                            .text_color(icon_styles.menu_item_check_color),
                    )
                }),
        )
        .child(label.to_string())
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                this.suppress_editor_mouse_up_for_current_menu_event(cx);
                this.close_context_menu(cx);
                handler(this, window, cx);
            }),
        )
        .into_any_element()
    }

    fn render_front_matter_type_choice_item(
        &self,
        choice: (usize, front_matter::FrontMatterType),
        is_active: bool,
        disabled_reason: Option<&'static str>,
        cx: &mut Context<Self>,
        handler: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let (index, target) = choice;
        let ms = &self.styles.context_menu;
        let icon_styles = &self.styles.context_menu;
        let enabled = disabled_reason.is_none();
        let icon_size = self.scaled(ms.menu_format_icon_size_px);
        let check_size = self.scaled(icon_styles.menu_item_check_size_px);
        let (icon_col_w, gap) = menu_icon_column_metrics(
            ms.menu_format_icon_size_px,
            icon_styles.menu_item_check_size_px,
            icon_styles.menu_item_action_gap_px,
        );
        let mut row_style = ms.item();
        row_style.control.gap_px = gap;
        row_style.control.disabled_opacity = 1.0;
        let item_id = format!("front-matter-type-{target:?}");
        let debug_id = item_id.clone();
        let item = crate::ui::list::list_item(
            row_style,
            crate::style::ControlState {
                disabled: !enabled,
                selected: self.workspace_menu_selected == Some(index),
                ..Default::default()
            },
            self.ui_scale,
        )
        .id(SharedString::from(item_id))
        .debug_selector(move || debug_id.clone())
        .on_hover(cx.listener(move |this, hovered, _, cx| {
            if enabled && *hovered && this.workspace_menu_selected != Some(index) {
                this.workspace_menu_selected = Some(index);
                cx.notify();
            }
        }))
        .child(
            div()
                .w(px(self.scaled(icon_col_w)))
                .h(px(icon_size))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .opacity(if enabled {
                    1.0
                } else {
                    self.styles.ui.spec.application.menu_disabled_label_opacity
                })
                .child(
                    svg()
                        .path(front_matter_type_icon(target))
                        .size(px(icon_size))
                        .text_color(icon_styles.menu_item_action_icon_color),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .opacity(if enabled {
                    1.0
                } else {
                    self.styles.ui.spec.application.menu_disabled_label_opacity
                })
                .child(crate::i18n::front_matter_type_label(
                    self.ui_language,
                    front_matter_type_label_key(target),
                )),
        )
        .child(
            div()
                .size(px(check_size))
                .flex_none()
                .when(is_active, |this| {
                    this.child(
                        svg()
                            .path(CHECK_SVG_PATH)
                            .size(px(check_size))
                            .text_color(icon_styles.menu_item_check_color),
                    )
                }),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                this.suppress_editor_mouse_up_for_current_menu_event(cx);
                if enabled {
                    this.close_context_menu(cx);
                    handler(this, cx);
                }
            }),
        );
        if let Some(reason) = disabled_reason {
            let editor = cx.entity().clone();
            item.tooltip(move |_, cx| {
                cx.new(|_| FrontMatterTypeMenuTooltip {
                    editor: editor.clone(),
                    text: reason.into(),
                })
                .into()
            })
            .into_any_element()
        } else {
            item.into_any_element()
        }
    }

    fn render_format_context_menu_item(
        &self,
        label: &str,
        icon_path: Option<&str>,
        shortcut: Option<SharedString>,
        is_selected: bool,
        is_active: bool,
        cx: &mut Context<Self>,
        handler: impl Fn(&mut Self, &mut gpui::Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        self.render_format_context_menu_item_with_hover_behavior(
            label,
            icon_path,
            shortcut,
            is_selected,
            is_active,
            FormatMenuHoverBehavior::None,
            cx,
            handler,
        )
    }

    fn render_format_context_menu_item_with_hover_behavior(
        &self,
        label: &str,
        icon_path: Option<&str>,
        shortcut: Option<SharedString>,
        is_selected: bool,
        is_active: bool,
        hover_behavior: FormatMenuHoverBehavior,
        cx: &mut Context<Self>,
        handler: impl Fn(&mut Self, &mut gpui::Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let ms = &self.styles.context_menu;
        let icon_path = icon_path.or_else(|| self.context_menu_icon_path(label));
        let icon_color = if is_active {
            ms.menu_format_active_text_color
        } else {
            ms.menu_format_icon_color
        };
        let icon_size = self.scaled(ms.menu_format_icon_size_px);
        let icon_gap = self.scaled(ms.menu_format_icon_gap_px);
        let icon_shared: Option<SharedString> =
            icon_path.map(|path| SharedString::from(path.to_string()));
        let shortcut_style = ShortcutRenderStyle {
            font_size_px: self.scaled(ms.menu_shortcut_font_size_px),
            font_family: ms.menu_shortcut_font_family,
            text_color: ms.menu_shortcut_text_color,
            gap_px: self.scaled(ms.menu_shortcut_gap_px),
        };
        let handler = self.shared_menu_handler(handler);
        let keyboard_handler = handler.clone();
        let item = crate::ui::list::list_item(
            self.styles.format_menu_item(is_active),
            crate::style::ControlState {
                selected: is_selected,
                ..Default::default()
            },
            self.ui_scale,
        )
        .justify_between()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(icon_gap))
                .child(
                    div()
                        .w(px(icon_size))
                        .h(px(icon_size))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_none()
                        .when_some(icon_shared, |this, path| {
                            this.child(svg().path(path).size(px(icon_size)).text_color(icon_color))
                        }),
                )
                .child(label.to_string()),
        )
        .when_some(shortcut, |this, shortcut| {
            if shortcut
                .chars()
                .any(|ch| matches!(ch, '⌘' | '⌥' | '⌃' | '⇧'))
            {
                this.child(div().child(render_shortcut(&shortcut, shortcut_style)))
            } else {
                this.child(
                    div()
                        .font_family(self.styles.editor.editor_monospace_font_family)
                        .text_size(px(self.scaled(ms.menu_shortcut_font_size_px)))
                        .text_color(ms.menu_shortcut_text_color)
                        .child(shortcut.to_string()),
                )
            }
        })
        .when(
            !matches!(hover_behavior, FormatMenuHoverBehavior::None),
            |this| {
                this.on_mouse_move(
                    cx.listener(move |this, event: &MouseMoveEvent, _window, cx| {
                        match hover_behavior {
                            FormatMenuHoverBehavior::None => {}
                            FormatMenuHoverBehavior::ClearSubmenu => {
                                if this.should_preserve_format_submenu(event.position) {
                                    return;
                                }
                                if this.context_submenu.take().is_some() {
                                    this.context_submenu_aim = None;
                                    this.context_submenu_hovered = false;
                                    cx.notify();
                                }
                            }
                        }
                    }),
                )
            },
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                this.suppress_editor_mouse_up_for_current_menu_event(cx);
                handler(this, window, cx);
            }),
        )
        .into_any_element();
        self.register_generic_menu_item(item, GenericMenuAction::Activate(keyboard_handler), cx)
    }

    fn render_format_submenu_trigger_item(
        &self,
        label: &str,
        icon_path: Option<&'static str>,
        submenu_kind: ContextMenuKind,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_format_submenu_trigger_item_with_selection(
            label,
            icon_path,
            submenu_kind,
            None,
            cx,
        )
    }

    fn render_format_submenu_trigger_item_with_resource(
        &self,
        label: &str,
        submenu_kind: ContextMenuKind,
        entry: ResourceMenuEntry,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_format_submenu_trigger_item_with_selection(
            label,
            None,
            submenu_kind,
            Some(MenuItemBehavior::Resource(entry)),
            cx,
        )
    }

    fn render_format_submenu_trigger_item_with_selection(
        &self,
        label: &str,
        icon_path: Option<&'static str>,
        submenu_kind: ContextMenuKind,
        selection: Option<MenuItemBehavior>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ms = &self.styles.context_menu;
        let icon_styles = &self.styles.context_menu;
        let is_open = self.context_submenu.as_ref() == Some(&submenu_kind);
        let icon_size = self.scaled(ms.menu_format_icon_size_px);
        // Export lives in the sidebar-style menus, the rest in the format menu;
        // each has to match its host's icon column or the label drifts.
        let (icon_col_w, icon_gap) = if matches!(submenu_kind, ContextMenuKind::Export { .. }) {
            let (column, gap) = menu_icon_column_metrics(
                ms.menu_format_icon_size_px,
                icon_styles.menu_item_check_size_px,
                icon_styles.menu_item_action_gap_px,
            );
            (self.scaled(column), self.scaled(gap))
        } else {
            (icon_size, self.scaled(ms.menu_format_icon_gap_px))
        };
        let arrow_size = (icon_size - self.scaled(2.0)).max(self.scaled(10.0));
        let icon_shared = icon_path.map(SharedString::from);
        let trigger_bounds = match submenu_kind {
            ContextMenuKind::FormatHeading => self.format_heading_trigger_bounds.clone(),
            ContextMenuKind::FormatMore => self.format_more_trigger_bounds.clone(),
            ContextMenuKind::Export { .. } => self.export_trigger_bounds.clone(),
            _ => Rc::new(Cell::new(None)),
        };

        let row = crate::ui::list::list_item(
            self.styles.menu_item(false),
            crate::style::ControlState {
                open: is_open,
                selected: selection
                    .as_ref()
                    .is_some_and(|selection| self.menu_item_selected(selection)),
                ..Default::default()
            },
            self.ui_scale,
        )
        .justify_between()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(icon_gap))
                .child(
                    div()
                        .w(px(icon_col_w))
                        .h(px(icon_col_w))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_none()
                        .when_some(icon_shared, |this, path| {
                            this.child(
                                svg()
                                    .path(path)
                                    .size(px(icon_size))
                                    .text_color(ms.menu_format_icon_color),
                            )
                        }),
                )
                .child(label.to_string()),
        )
        .child(
            svg()
                .path("assets/icons/navigation/right.svg")
                .size(px(arrow_size))
                .text_color(ms.menu_shortcut_text_color),
        )
        .on_mouse_move({
            let submenu_kind = submenu_kind.clone();
            let selection = selection.clone();
            cx.listener(move |this, event: &MouseMoveEvent, _window, cx| {
                if let Some(selection) = &selection {
                    this.select_menu_item(selection, cx);
                }
                this.context_submenu_aim = Some(ContextSubmenuAim {
                    origin: event.position,
                });
                this.context_submenu_hovered = false;
                if this.context_submenu.as_ref() != Some(&submenu_kind) {
                    this.table_adjustment_menu = TableAdjustmentMenu::default();
                    this.context_submenu = Some(submenu_kind.clone());
                    cx.notify();
                }
            })
        })
        .on_mouse_down(MouseButton::Left, {
            let submenu_kind = submenu_kind.clone();
            cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                if let Some(selection) = &selection {
                    this.select_menu_item(selection, cx);
                }
                this.context_submenu_aim = Some(ContextSubmenuAim {
                    origin: event.position,
                });
                this.context_submenu_hovered = false;
                this.table_adjustment_menu = TableAdjustmentMenu::default();
                this.context_submenu = Some(submenu_kind.clone());
                cx.notify();
            })
        })
        .into_any_element();

        let trigger = div()
            .when(
                matches!(submenu_kind, ContextMenuKind::Export { .. }),
                |this| this.debug_selector(|| "export-menu-trigger".to_string()),
            )
            .w_full()
            .h(px(self.scaled(ms.menu_item_height_px)))
            .on_children_prepainted(move |bounds: Vec<Bounds<Pixels>>, _, _| {
                trigger_bounds.set(bounds.first().copied());
            })
            .child(row)
            .into_any_element();
        let trigger = self.register_generic_menu_item(
            trigger,
            GenericMenuAction::Submenu(submenu_kind.clone()),
            cx,
        );
        if matches!(submenu_kind, ContextMenuKind::Table { .. }) {
            SelectionToolbarHoverRegion {
                child: trigger,
                editor: cx.entity().clone(),
                region: "table-parent-trigger",
                menu_kind: None,
            }
            .into_any_element()
        } else {
            trigger
        }
    }

    fn render_context_menu_separator(&self) -> AnyElement {
        self.count_generic_menu_row();
        crate::ui::surface::separator(self.styles.context_menu.separator(), 1.0).into_any_element()
    }

    fn count_generic_menu_row(&self) {
        if self.generic_menu_active() {
            let row = if self.generic_menu.rendering_submenu.get() {
                &self.generic_menu.submenu_row
            } else {
                &self.generic_menu.main_row
            };
            row.set(row.get() + 1);
        }
    }

    fn starred_sidebar_menu_rows(&self, path: &Path) -> Vec<ResourceMenuRow> {
        use crate::i18n::TextKey;
        use file_tree::ResourceMenuAction as Action;

        let paths = self.sidebar_context_paths(path);
        let count = paths.len();
        let resource = moeka_fs::path::ResourcePath::local(path);
        let resources: Vec<_> = paths
            .iter()
            .map(|path| moeka_fs::path::ResourcePath::local(path))
            .collect();
        let clipboard = self.file_clipboard.as_ref().map(|clipboard| {
            (
                clipboard
                    .paths
                    .iter()
                    .map(|path| moeka_fs::path::ResourcePath::local(path))
                    .collect(),
                clipboard.is_cut,
            )
        });
        let workspace = self.active_starred_workspace_key();
        let mut rows = Vec::new();
        let mut add = |action, label: String| {
            rows.push(ResourceMenuRow {
                entry: Some(ResourceMenuEntry {
                    action,
                    resource: resource.clone(),
                    paths: resources.clone(),
                    is_dir: false,
                    generation: self.remote_generation,
                    starred: action == Action::Star,
                    clipboard: if action == Action::Paste {
                        clipboard.clone()
                    } else {
                        None
                    },
                    starred_workspace: Some(workspace.clone()),
                }),
                label,
            });
        };
        if is_markdown_file(path) {
            add(Action::Export, self.t(TextKey::Export).to_owned());
            add(Action::Separator, String::new());
        }
        add(
            Action::Star,
            self.sidebar_counted_label(self.t(TextKey::Unstar), count),
        );
        add(Action::Separator, String::new());
        if self.selected_sidebar_paths.len() <= 1 {
            add(Action::Rename, self.t(TextKey::Rename).to_owned());
        }
        add(
            Action::Delete,
            if count > 1 {
                crate::i18n::delete_items_label(self.ui_language, count)
            } else {
                self.t(TextKey::Delete).to_owned()
            },
        );
        add(Action::Separator, String::new());
        for (action, key) in [(Action::Cut, TextKey::Cut), (Action::Copy, TextKey::Copy)] {
            add(action, self.sidebar_counted_label(self.t(key), count));
        }
        if let Some(clipboard) = &self.file_clipboard {
            let count = Self::filter_nested_paths(&clipboard.paths.iter().cloned().collect()).len();
            add(
                Action::Paste,
                self.sidebar_counted_label(self.t(TextKey::Paste), count),
            );
        }
        add(Action::Separator, String::new());
        for (action, key, relative) in [
            (Action::CopyPath, TextKey::CopyPath, false),
            (Action::CopyRelativePath, TextKey::CopyRelativePath, true),
        ] {
            if self.sidebar_paths_copy_text(path, relative).is_some() {
                add(action, self.t(key).to_owned());
            }
        }
        add(Action::Separator, String::new());
        add(Action::Reveal, self.t(TextKey::RevealInFinder).to_owned());
        for row in &mut rows {
            if row
                .entry
                .as_ref()
                .is_some_and(|entry| entry.action == Action::Separator)
            {
                row.entry = None;
            }
        }
        rows
    }

    fn activate_resource_menu_entry(
        &mut self,
        entry: &ResourceMenuEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = &entry.starred_workspace else {
            self.perform_resource_menu_action(
                entry.action,
                &entry.resource,
                &entry.paths,
                entry.is_dir,
                window,
                cx,
            );
            return;
        };
        let Ok(path) = entry.resource.local_path() else {
            self.report_changed_resource_menu(entry, cx);
            return;
        };
        if self.active_starred_workspace_key() != *workspace
            || !self
                .starred_sidebar_menu_rows(&path)
                .iter()
                .any(|row| row.entry.as_ref() == Some(entry))
        {
            self.report_changed_resource_menu(entry, cx);
            return;
        }
        let paths = match entry
            .paths
            .iter()
            .map(|path| path.local_path())
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(paths) => paths,
            Err(_) => {
                self.report_changed_resource_menu(entry, cx);
                return;
            }
        };
        use file_tree::ResourceMenuAction as Action;
        match entry.action {
            Action::Star => {
                let mut changed = false;
                for path in &paths {
                    changed |= self
                        .app_settings
                        .remove_starred_file(workspace, &Self::normalize_sidebar_path(path));
                }
                if changed {
                    self.app_settings.save();
                }
            }
            Action::Rename => self.start_starred_rename(path, window, cx),
            Action::Delete => self.show_sidebar_delete_dialog(paths, cx),
            Action::Cut | Action::Copy => self.set_local_file_tree_clipboard(FileClipboard {
                paths: paths
                    .iter()
                    .map(|path| Self::normalize_sidebar_path(path))
                    .collect(),
                is_cut: entry.action == Action::Cut,
            }),
            Action::Paste => self.paste_into_dir(
                path.parent()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| self.sidebar_root.clone()),
                cx,
            ),
            Action::CopyPath | Action::CopyRelativePath => {
                if let Some(text) =
                    self.sidebar_paths_copy_text(&path, entry.action == Action::CopyRelativePath)
                {
                    self.copy_text_to_clipboard(text, cx);
                } else {
                    self.report_changed_resource_menu(entry, cx);
                }
            }
            Action::Reveal => self.reveal_paths_in_file_manager(&paths, cx),
            _ => self.report_changed_resource_menu(entry, cx),
        }
        cx.notify();
    }

    fn render_inline_turn_into_menu(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let line = self
            .buffer
            .offset_to_line_col(self.cursor.selection_range().start)
            .0;
        let current_action = self
            .decorations
            .get(line)
            .map(|dec| line_format_action(&dec.block_type))
            .unwrap_or(FormatMenuAction::Paragraph);
        let sections = inline_turn_into_sections();
        let mut items = Vec::new();
        for (section_index, section) in sections.into_iter().enumerate() {
            if section_index > 0 {
                items.push(self.render_context_menu_separator());
            }
            for (action, icon) in section {
                let label = self.format_action_label(action);
                let is_active = current_action == action;
                items.push(self.render_format_context_menu_item(
                    &label,
                    Some(icon),
                    None,
                    false,
                    is_active,
                    cx,
                    move |this, _, cx| {
                        this.execute_format_menu_action(action, cx);
                    },
                ));
            }
        }
        items
    }

    fn render_inline_format_more_menu(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let active_actions = self.active_inline_format_actions();
        let sections = inline_format_more_sections();
        let mut items = Vec::new();
        for (section_index, section) in sections.into_iter().enumerate() {
            if section_index > 0 {
                items.push(self.render_context_menu_separator());
            }
            for (action, icon, shortcut) in section {
                let label = self.format_action_label(action);
                let is_active = active_actions.contains(&action);
                items.push(self.render_format_context_menu_item(
                    &label,
                    Some(icon),
                    shortcut,
                    false,
                    is_active,
                    cx,
                    move |this, _, cx| {
                        this.execute_format_menu_action(action, cx);
                    },
                ));
            }
        }
        items
    }

    fn render_heading_context_menu(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let active_actions = self.active_format_actions();
        let heading_items = [
            (Some(HEADING_1_SVG_PATH), FormatMenuAction::Heading1),
            (Some(HEADING_2_SVG_PATH), FormatMenuAction::Heading2),
            (Some(HEADING_3_SVG_PATH), FormatMenuAction::Heading3),
            (Some(HEADING_4_SVG_PATH), FormatMenuAction::Heading4),
            (Some(HEADING_5_SVG_PATH), FormatMenuAction::Heading5),
            (Some(HEADING_6_SVG_PATH), FormatMenuAction::Heading6),
            (None, FormatMenuAction::Paragraph),
        ];

        heading_items
            .iter()
            .map(|&(icon, action)| {
                let is_active = if action == FormatMenuAction::Paragraph {
                    self.current_heading_action().is_none()
                } else {
                    active_actions.contains(&action)
                };
                let label = self.format_action_label(action);
                self.render_format_context_menu_item(
                    &label,
                    icon,
                    None,
                    false,
                    is_active,
                    cx,
                    move |this, _, cx| {
                        this.execute_format_menu_action(action, cx);
                    },
                )
            })
            .collect()
    }

    fn render_image_context_menu(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut items: Vec<AnyElement> = [
            (FormatMenuAction::EditImageDescription, false),
            (FormatMenuAction::EditImageUrl, false),
            (FormatMenuAction::DeleteImage, true),
            (FormatMenuAction::SelectImageFile, false),
        ]
        .into_iter()
        .map(|(action, is_destructive)| {
            let label = self.format_action_label(action);
            self.render_context_menu_item(&label, is_destructive, cx, move |this, _, cx| {
                this.execute_format_menu_action(action, cx);
            })
        })
        .collect();

        items.push(self.render_context_menu_item(
            &format!("{}...", self.t(crate::i18n::TextKey::SaveAs)),
            false,
            cx,
            |this, _, cx| this.save_current_markdown_image_as(cx),
        ));
        if let Some(image_source) = self.current_markdown_image_source() {
            let image_source = image_source.to_string();
            let label = self.t(crate::i18n::TextKey::CopyToClipboard).to_string();
            items.push(self.render_format_context_menu_item(
                &label,
                Some(MENU_COPY_SVG_PATH),
                None,
                false,
                false,
                cx,
                move |this, _, cx| {
                    this.copy_markdown_image_to_clipboard(image_source.clone(), cx);
                },
            ));
        }

        if let Some(image_path) = self.current_markdown_image_path() {
            if self.workspace_root_for_path(&image_path).is_some() {
                let reveal_path = image_path.clone();
                let label = self.t(crate::i18n::TextKey::RevealInFileTree).to_string();
                items.push(self.render_format_context_menu_item(
                    &label,
                    Some(MENU_LOCATE_SVG_PATH),
                    None,
                    false,
                    false,
                    cx,
                    move |this, _, cx| {
                        this.close_context_menu(cx);
                        this.locate_path_in_sidebar(reveal_path.clone(), cx);
                    },
                ));
            }

            {
                let reveal_path = image_path;
                let label = self.t(crate::i18n::TextKey::RevealInFinder).to_string();
                items.push(self.render_format_context_menu_item(
                    &label,
                    Some(MENU_LOCATE_SVG_PATH),
                    None,
                    false,
                    false,
                    cx,
                    move |this, _, cx| {
                        this.context_menu = None;
                        this.reveal_in_file_manager(&reveal_path, cx);
                        cx.notify();
                    },
                ));
            }
        }

        items
    }

    pub(crate) fn render_format_toolbar(
        &self,
        pane_width: f32,
        opacity: f32,
        interactive: bool,
        _track_line_hover: bool,
        active_line: Option<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fts = &self.styles.format_toolbar;
        let active_actions = active_line
            .map(|line| self.active_format_actions_for_line(line))
            .unwrap_or_else(|| self.active_format_actions());
        let metrics = FormatToolbarMetrics {
            button: self.scaled(fts.format_toolbar_btn_size_px),
            gap: self.scaled(fts.format_toolbar_gap_px),
            padding: self.scaled(fts.format_toolbar_padding_x_px),
            border: self.scaled(fts.format_toolbar_border_width_px),
        };
        let available_width = if pane_width.is_finite() {
            pane_width.max(0.0)
        } else {
            0.0
        };
        let (rows, natural_width) = format_toolbar_layout(metrics);
        if natural_width > available_width {
            return div().into_any_element();
        }

        let mut bar =
            crate::ui::surface::surface(&self.styles.format_surface(opacity), self.ui_scale)
                .id("format-toolbar")
                .w(px(natural_width))
                .min_w(px(natural_width))
                .max_w(px(available_width))
                .flex_none()
                .flex()
                .flex_col()
                .items_start()
                .py(px(metrics.padding))
                .gap(px(metrics.gap))
                .when(interactive, |this| this.occlude())
                .cursor(CursorStyle::Arrow)
                .when(interactive, |this| {
                    this.on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        }),
                    )
                });

        for (row_index, entries) in rows.into_iter().enumerate() {
            let mut row = div()
                .id(SharedString::from(format!(
                    "format-toolbar-row-{row_index}"
                )))
                .h(px(metrics.button))
                .w_full()
                .flex()
                .items_center()
                .gap(px(metrics.gap))
                .px(px(metrics.padding));
            for entry in entries {
                row = match entry {
                    FormatToolbarEntry::MoreMenu => {
                        row.child(self.render_format_toolbar_more_button(interactive, cx))
                    }
                    FormatToolbarEntry::Action {
                        action,
                        icon,
                        shortcut,
                    } => {
                        let is_active = active_actions.contains(&action);
                        row.child(self.render_format_toolbar_button(
                            self.format_action_label(action),
                            Some(icon),
                            shortcut,
                            is_active,
                            interactive,
                            cx,
                            move |this, _, cx| this.execute_format_menu_action(action, cx),
                        ))
                    }
                };
            }
            bar = bar.child(row);
        }

        let target_line = active_line.unwrap_or_else(|| self.cursor_line());
        bar = bar.child(div().w_full().py(px(self.scaled(2.0))).child(
            crate::ui::surface::separator(self.styles.context_menu.separator(), 1.0),
        ));
        bar = bar.child(self.render_format_toolbar_footer_action(
            "format-toolbar-duplicate-line",
            MENU_COPY_SVG_PATH,
            crate::i18n::command_label(self.ui_language, "duplicate_line").to_string(),
            false,
            metrics,
            interactive,
            cx,
            move |this, cx| this.duplicate_line_at(target_line, cx),
        ));
        bar = bar.child(self.render_format_toolbar_footer_action(
            "format-toolbar-copy-line",
            MENU_COPY_SVG_PATH,
            self.t(crate::i18n::TextKey::Copy).to_string(),
            false,
            metrics,
            interactive,
            cx,
            move |this, cx| this.copy_line_at(target_line, cx),
        ));
        bar = bar.child(self.render_format_toolbar_footer_action(
            "format-toolbar-delete-line",
            MENU_DELETE_SVG_PATH,
            self.t(crate::i18n::TextKey::Delete).to_string(),
            true,
            metrics,
            interactive,
            cx,
            move |this, cx| this.delete_line_at(target_line, cx),
        ));

        if let Some(ContextMenuKind::TableResize { table_start_line }) =
            self.format_toolbar_table_target(active_line)
        {
            bar = bar.child(div().w_full().py(px(self.scaled(2.0))).child(
                crate::ui::surface::separator(self.styles.context_menu.separator(), 1.0),
            ));
            let kind = ContextMenuKind::TableResize { table_start_line };
            let hover_kind = kind.clone();
            let trigger_bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
            let click_bounds = trigger_bounds.clone();
            let label = crate::i18n::table_adjustment_label(self.ui_language, false);
            let row = crate::ui::interaction::focusable_control(
                crate::ui::list::list_item(
                    self.styles.format_footer_row(),
                    Default::default(),
                    self.ui_scale,
                )
                .id("format-toolbar-table-adjustment"),
                interactive,
                self.styles
                    .format_footer_row()
                    .control
                    .ring
                    .shadows(self.ui_scale),
            )
            .h_auto()
            .min_h(px(self.scaled(self.styles.context_menu.menu_item_height_px)))
            .child(
                div()
                    .size(px(metrics.button))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        svg()
                            .path(FMT_TABLE_SVG)
                            .size(px(self.scaled(fts.format_toolbar_icon_size_px)))
                            .text_color(fts.format_toolbar_icon_color),
                    ),
            )
            .child(div().flex_1().min_w_0().child(label))
            .child(
                svg()
                    .path("assets/icons/navigation/right.svg")
                    .size(px(self.scaled(12.0)))
                    .text_color(fts.format_toolbar_icon_color),
            )
            .when(interactive, |this| {
                this.on_click(cx.listener(move |this, _, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.open_selection_toolbar_menu(kind.clone(), click_bounds.get(), cx);
                }))
            });
            bar = bar.child(SelectionToolbarHoverRegion {
                child: div()
                    .w_full()
                    .on_children_prepainted(move |bounds: Vec<Bounds<Pixels>>, _, _| {
                        trigger_bounds.set(bounds.first().copied());
                    })
                    .child(row)
                    .into_any_element(),
                editor: cx.entity().clone(),
                region: "table-adjustment-trigger",
                menu_kind: interactive.then_some(hover_kind),
            });
            bar = bar.child(
                crate::ui::interaction::focusable_control(
                    crate::ui::list::list_item(
                        self.styles.format_footer_row(),
                        Default::default(),
                        self.ui_scale,
                    )
                    .id("format-toolbar-table-source"),
                    interactive,
                    self.styles
                        .format_footer_row()
                        .control
                        .ring
                        .shadows(self.ui_scale),
                )
                .h_auto()
                .min_h(px(self.scaled(self.styles.context_menu.menu_item_height_px)))
                .child(
                    div()
                        .size(px(metrics.button))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            svg()
                                .path(FMT_CODE_SVG)
                                .size(px(self.scaled(fts.format_toolbar_icon_size_px)))
                                .text_color(fts.format_toolbar_icon_color),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(crate::i18n::table_source_view_label(self.ui_language)),
                )
                .when(interactive, |this| {
                    this.on_click(cx.listener(move |this, _, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        this.show_table_source(table_start_line, cx);
                    }))
                }),
            );
        }

        bar.into_any_element()
    }

    fn render_format_toolbar_footer_action(
        &self,
        id: &'static str,
        icon: &'static str,
        label: String,
        destructive: bool,
        metrics: FormatToolbarMetrics,
        interactive: bool,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let fts = &self.styles.format_toolbar;
        let row_style = self.styles.format_footer_row();
        let ring = row_style.control.ring.shadows(self.ui_scale);
        let text_color = if destructive {
            self.styles.context_menu.menu_item_danger_text_color
        } else {
            row_style.control.normal.foreground
        };
        let icon_color = if destructive {
            self.styles.context_menu.menu_item_danger_text_color
        } else {
            fts.format_toolbar_icon_color
        };
        let action = Rc::new(action);
        let mouse_action = action.clone();
        crate::ui::interaction::focusable_control(
            crate::ui::list::list_item(row_style, Default::default(), self.ui_scale).id(id),
            interactive,
            ring,
        )
        .h_auto()
        .min_h(px(self.scaled(self.styles.context_menu.menu_item_height_px)))
        .child(
            div()
                .size(px(metrics.button))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    svg()
                        .path(icon)
                        .size(px(self.scaled(fts.format_toolbar_icon_size_px)))
                        .text_color(icon_color),
                ),
        )
        .child(div().flex_1().min_w_0().text_color(text_color).child(label))
        .when(interactive, |this| {
            this.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    mouse_action(this, cx);
                }),
            )
            .on_click(cx.listener(
                move |this, event: &gpui::ClickEvent, window, cx| {
                    if matches!(event, gpui::ClickEvent::Keyboard(_)) {
                        window.prevent_default();
                        cx.stop_propagation();
                        action(this, cx);
                        if this.dialog.is_none() && !this.context_menu_takes_focus() {
                            window.focus(&this.focus_handle);
                        }
                    }
                },
            ))
        })
        .into_any_element()
    }

    pub(crate) fn duplicate_line_at(&mut self, line: usize, cx: &mut Context<Self>) {
        if self.active_tab_is_read_only()
            || !self.active_tab_uses_markdown_editor()
            || line >= self.buffer.line_count()
            || !self.begin_content_edit(cx)
        {
            self.dismiss_line_format_toolbar(cx);
            return;
        }
        self.checkpoint();
        let line_end = self.buffer.line_end(line);
        let content = self.buffer.line_content(line).to_string();
        let insertion = format!("\n{content}");
        self.buffer.replace(line_end..line_end, &insertion);
        self.cursor
            .move_to(line_end + 1 + content.len(), &self.buffer);
        self.reset_cursor_visual_targeting();
        self.reparse();
        self.dismiss_line_format_toolbar(cx);
        self.pause_blinking(cx);
        cx.notify();
    }

    pub(crate) fn copy_line_at(&mut self, line: usize, cx: &mut Context<Self>) {
        if line >= self.buffer.line_count() {
            self.dismiss_line_format_toolbar(cx);
            return;
        }
        let content = self.buffer.line_content(line).to_string();
        self.copy_text_to_clipboard(content, cx);
        self.dismiss_line_format_toolbar(cx);
    }

    pub(crate) fn delete_line_at(&mut self, line: usize, cx: &mut Context<Self>) {
        if self.active_tab_is_read_only()
            || !self.active_tab_uses_markdown_editor()
            || line >= self.buffer.line_count()
            || !self.begin_content_edit(cx)
        {
            self.dismiss_line_format_toolbar(cx);
            return;
        }
        self.checkpoint();
        let line_count = self.buffer.line_count();
        let line_start = self.buffer.line_start(line);
        let line_end = self.buffer.line_end(line);
        let delete_range = if line_count <= 1 {
            0..self.buffer.len()
        } else if line + 1 < line_count {
            line_start..self.buffer.line_start(line + 1)
        } else {
            line_start.saturating_sub(1)..line_end
        };
        let target_offset = delete_range.start;
        self.buffer.replace(delete_range, "");
        self.cursor
            .move_to(target_offset.min(self.buffer.len()), &self.buffer);
        self.reset_cursor_visual_targeting();
        self.reparse();
        self.dismiss_line_format_toolbar(cx);
        self.pause_blinking(cx);
        cx.notify();
    }

    pub(crate) fn render_inline_format_toolbar(
        &self,
        pane_width: f32,
        interactive: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fts = &self.styles.format_toolbar;
        let btn_size = self.scaled(fts.format_toolbar_btn_size_px);
        let icon_size = self.scaled(fts.format_toolbar_icon_size_px);
        let gap = self.scaled(fts.format_toolbar_gap_px);
        let padding = self.scaled(fts.format_toolbar_padding_x_px);
        let sep_w = self.scaled(fts.format_toolbar_separator_width_px).max(1.0);
        let sep_h = self.scaled(fts.format_toolbar_separator_height_px);
        let sep_margin = self.scaled(fts.format_toolbar_separator_margin_x_px);
        let available_width = if pane_width.is_finite() {
            pane_width.max(0.0)
        } else {
            0.0
        };
        if available_width <= btn_size * 4.0 {
            return div().into_any_element();
        }

        let active_actions = self.active_inline_format_actions();
        let current_block_line = self
            .buffer
            .offset_to_line_col(self.cursor.selection_range().start)
            .0;
        let current_block_action = self
            .decorations
            .get(current_block_line)
            .map(|dec| line_format_action(&dec.block_type))
            .unwrap_or(FormatMenuAction::Paragraph);
        let block_icon = format_action_icon(current_block_action);
        let heading_open = self
            .context_menu
            .as_ref()
            .is_some_and(|menu| matches!(menu.kind, ContextMenuKind::FormatHeading))
            && self.inline_format_toolbar_owns_menu();
        let more_open = self
            .context_menu
            .as_ref()
            .is_some_and(|menu| matches!(menu.kind, ContextMenuKind::FormatMore))
            && self.inline_format_toolbar_owns_menu();

        let separator = || {
            div()
                .w(px(sep_w))
                .h(px(sep_h))
                .mx(px(sep_margin))
                .flex_none()
                .bg(fts.format_toolbar_separator_color)
        };

        let heading_bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
        let heading_mouse_bounds = heading_bounds.clone();
        let heading_key_bounds = heading_bounds.clone();
        let heading_group = SharedString::from("inline-format-toolbar-block");
        let heading_hover_color = fts.format_toolbar_icon_hover_color;
        let heading_style = self.styles.format_button(heading_open);
        let heading_btn = crate::ui::interaction::focusable_control(
            crate::ui::button::icon_button(
                "inline-format-toolbar-block",
                heading_style,
                Default::default(),
                self.ui_scale,
            ),
            interactive,
            heading_style.ring.shadows(self.ui_scale),
        )
        .w_auto()
        .px(px(self.scaled(4.0)))
        .gap(px(self.scaled(2.0)))
        .group(heading_group.clone())
        .debug_selector(|| "inline-format-toolbar-block".to_string())
        .child(
            svg()
                .path(block_icon)
                .size(px(icon_size))
                .text_color(heading_style.normal.foreground)
                .group_hover(heading_group.clone(), move |style| {
                    style.text_color(heading_hover_color)
                }),
        )
        .child(
            svg()
                .path("assets/icons/navigation/arrow-down.svg")
                .size(px(self.scaled(10.0)))
                .text_color(heading_style.normal.foreground)
                .group_hover(heading_group, move |style| {
                    style.text_color(heading_hover_color)
                }),
        )
        .when(interactive, |this| {
            this.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.toggle_inline_toolbar_menu(
                        ContextMenuKind::FormatHeading,
                        heading_mouse_bounds.get(),
                        cx,
                    );
                }),
            )
            .on_click(cx.listener(
                move |this, event: &gpui::ClickEvent, window, cx| {
                    if matches!(event, gpui::ClickEvent::Keyboard(_)) {
                        window.prevent_default();
                        cx.stop_propagation();
                        this.toggle_inline_toolbar_menu(
                            ContextMenuKind::FormatHeading,
                            heading_key_bounds.get(),
                            cx,
                        );
                    }
                },
            ))
        });

        let more_bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
        let more_click_bounds = more_bounds.clone();
        let more_btn = self.render_format_toolbar_button(
            self.more_formats_menu_label().to_string(),
            None,
            None,
            more_open,
            interactive,
            cx,
            move |this, _, cx| {
                this.toggle_inline_toolbar_menu(
                    ContextMenuKind::FormatMore,
                    more_click_bounds.get(),
                    cx,
                );
            },
        );

        let height = btn_size + padding * 2.0;
        let full_corners = self.styles.ui.spec.appearance.corners == crate::style::UiCorners::Full;
        let mut bar = crate::ui::surface::surface(&self.styles.format_surface(1.0), self.ui_scale)
            .id("inline-format-toolbar")
            .when(full_corners, |this| this.rounded(px(height * 0.5)))
            .max_w(px(available_width))
            .flex_none()
            .flex()
            .items_center()
            .h(px(height))
            .px(px(if full_corners {
                padding + self.scaled(2.0)
            } else {
                padding
            }))
            .gap(px(gap))
            .when(interactive, |this| this.occlude())
            .cursor(CursorStyle::Arrow)
            .when(interactive, |this| {
                this.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    }),
                )
            })
            .child(SelectionToolbarHoverRegion {
                child: div()
                    .flex_none()
                    .on_children_prepainted(move |bounds: Vec<Bounds<Pixels>>, _, _| {
                        heading_bounds.set(bounds.first().copied());
                    })
                    .child(heading_btn)
                    .into_any_element(),
                editor: cx.entity().clone(),
                region: "inline-heading-trigger",
                menu_kind: interactive.then_some(ContextMenuKind::FormatHeading),
            })
            .child(separator());

        for (action, icon, shortcut) in inline_format_toolbar_actions() {
            let is_active = active_actions.contains(&action);
            bar = bar.child(self.render_format_toolbar_button(
                self.format_action_label(action),
                Some(icon),
                shortcut,
                is_active,
                interactive,
                cx,
                move |this, _, cx| this.execute_format_menu_action(action, cx),
            ));
        }

        bar = bar.child(separator()).child(SelectionToolbarHoverRegion {
            child: div()
                .flex_none()
                .on_children_prepainted(move |bounds: Vec<Bounds<Pixels>>, _, _| {
                    more_bounds.set(bounds.first().copied());
                })
                .child(more_btn)
                .into_any_element(),
            editor: cx.entity().clone(),
            region: "inline-more-trigger",
            menu_kind: interactive.then_some(ContextMenuKind::FormatMore),
        });

        bar.into_any_element()
    }

    pub(crate) fn inline_format_toolbar_owns_menu(&self) -> bool {
        self.line_format_toolbar_line.is_none()
            && self.inline_format_toolbar_menu_open
            && self.context_menu.as_ref().is_some_and(|menu| {
                matches!(
                    menu.kind,
                    ContextMenuKind::FormatHeading | ContextMenuKind::FormatMore
                )
            })
    }

    fn toggle_inline_toolbar_menu(
        &mut self,
        kind: ContextMenuKind,
        bounds: Option<Bounds<Pixels>>,
        cx: &mut Context<Self>,
    ) {
        if self
            .context_menu
            .as_ref()
            .is_some_and(|menu| menu.kind == kind)
        {
            self.close_context_menu(cx);
            return;
        }
        let position = bounds
            .map(|bounds| Point::new(bounds.left(), bounds.bottom()))
            .unwrap_or_else(|| self.cursor_screen_position());
        self.open_context_menu(ContextMenu { position, kind }, true, cx);
        self.inline_format_toolbar_menu_open = true;
    }

    fn format_toolbar_table_target(&self, active_line: Option<usize>) -> Option<ContextMenuKind> {
        let line = active_line.unwrap_or_else(|| self.cursor_line());
        let info = self.decorations.get(line)?.table_info.as_ref()?;
        if info.is_front_matter {
            return None;
        }
        Some(ContextMenuKind::TableResize {
            table_start_line: info.table_start_line,
        })
    }

    fn render_format_toolbar_button(
        &self,
        label: String,
        icon: Option<&'static str>,
        _shortcut: Option<SharedString>,
        is_active: bool,
        interactive: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, bool, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let fts = &self.styles.format_toolbar;
        let group_name = SharedString::from(format!("format-toolbar-{label}"));
        let hover_color = fts.format_toolbar_icon_hover_color;
        let style = self.styles.format_button(is_active);
        let icon_color = style.normal.foreground;
        let icon_size = self.scaled(fts.format_toolbar_icon_size_px);
        let on_click = Rc::new(on_click);

        let button_id = SharedString::from(format!("format-toolbar-btn-{label}"));
        let button = crate::ui::interaction::focusable_control(
            crate::ui::button::icon_button(button_id, style, Default::default(), self.ui_scale),
            interactive,
            style.ring.shadows(self.ui_scale),
        )
        .debug_selector(move || icon.unwrap_or("format-toolbar-more").to_string())
        .group(group_name.clone())
        .when_some(icon, |this, icon| {
            this.child(
                svg()
                    .path(icon)
                    .size(px(icon_size))
                    .text_color(icon_color)
                    .group_hover(group_name.clone(), move |style| {
                        style.text_color(hover_color)
                    }),
            )
        })
        .when(icon.is_none(), |this| {
            this.child(crate::ui::decoration::ellipsis_with_hover(
                self.styles.format_ellipsis(icon_color),
                self.ui_scale,
                Some((group_name.clone(), hover_color)),
            ))
        })
        .when(interactive, |this| {
            let mouse_action = on_click.clone();
            this.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    mouse_action(this, false, cx);
                }),
            )
            .on_click(cx.listener(
                move |this, event: &gpui::ClickEvent, window, cx| {
                    if matches!(event, gpui::ClickEvent::Keyboard(_)) {
                        window.prevent_default();
                        cx.stop_propagation();
                        on_click(this, true, cx);
                        if this.dialog.is_none() && !this.context_menu_takes_focus() {
                            window.focus(&this.focus_handle);
                        }
                    }
                },
            ))
        });

        button.into_any_element()
    }

    pub(crate) fn format_toolbar_owns_hover_menu(&self) -> bool {
        self.line_format_toolbar_line.is_some()
            && self.context_menu.as_ref().is_some_and(|menu| {
                matches!(
                    menu.kind,
                    ContextMenuKind::FormatHeading
                        | ContextMenuKind::FormatMore
                        | ContextMenuKind::Table { .. }
                        | ContextMenuKind::TableResize { .. }
                )
            })
    }

    fn open_selection_toolbar_menu(
        &mut self,
        kind: ContextMenuKind,
        bounds: Option<Bounds<Pixels>>,
        cx: &mut Context<Self>,
    ) {
        let is_inline = self.line_format_toolbar_line.is_none()
            && self.inline_format_toolbar_bounds.is_some()
            && matches!(
                kind,
                ContextMenuKind::FormatHeading | ContextMenuKind::FormatMore
            );
        if self.line_format_toolbar_line.is_none() && !is_inline {
            return;
        }
        self.selection_toolbar_menu_hover.close_task = None;
        if self
            .context_menu
            .as_ref()
            .is_some_and(|menu| menu.kind == kind)
        {
            return;
        }
        let position = bounds
            .map(|bounds| Point::new(bounds.left(), bounds.bottom()))
            .unwrap_or_else(|| self.cursor_screen_position());
        self.open_context_menu(ContextMenu { position, kind }, true, cx);
        if is_inline {
            self.inline_format_toolbar_menu_open = true;
        }
    }

    fn schedule_selection_toolbar_menu(
        &mut self,
        region: &'static str,
        kind: ContextMenuKind,
        bounds: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if self
            .context_menu
            .as_ref()
            .is_some_and(|menu| menu.kind == kind)
            || self.selection_toolbar_menu_hover.open_region == Some(region)
        {
            return;
        }
        self.selection_toolbar_menu_hover.open_epoch =
            self.selection_toolbar_menu_hover.open_epoch.wrapping_add(1);
        let epoch = self.selection_toolbar_menu_hover.open_epoch;
        self.selection_toolbar_menu_hover.open_region = Some(region);
        self.selection_toolbar_menu_hover.open_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(180))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.selection_toolbar_menu_hover.open_epoch == epoch
                    && this.selection_toolbar_menu_hover.open_region == Some(region)
                {
                    this.selection_toolbar_menu_hover.open_region = None;
                    this.open_selection_toolbar_menu(kind, Some(bounds), cx);
                }
            });
        }));
    }

    fn cancel_selection_toolbar_menu_open(&mut self, region: &'static str) {
        if self.selection_toolbar_menu_hover.open_region == Some(region) {
            self.selection_toolbar_menu_hover.open_epoch =
                self.selection_toolbar_menu_hover.open_epoch.wrapping_add(1);
            self.selection_toolbar_menu_hover.open_region = None;
            self.selection_toolbar_menu_hover.open_task = None;
        }
    }

    fn update_selection_toolbar_menu_hover(
        &mut self,
        region: &'static str,
        hovered: bool,
        hitbox: &gpui::Hitbox,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) {
        if self.format_toolbar_menu_origin.is_some() || self.generic_menu.keyboard_navigation {
            self.selection_toolbar_menu_hover.close_task = None;
            return;
        }
        if !self.format_toolbar_owns_hover_menu()
            && !self.inline_format_toolbar_owns_menu()
            && !matches!(self.context_submenu, Some(ContextMenuKind::Table { .. }))
            && self.table_adjustment_menu.popup_table.is_none()
        {
            return;
        }
        let state = &mut self.selection_toolbar_menu_hover;
        state.regions.retain(|_, hitbox| hitbox.is_hovered(window));
        if hovered {
            state.regions.insert(region, hitbox.clone());
        } else {
            state.regions.remove(region);
        }
        if !state.regions.is_empty() {
            state.close_task = None;
            return;
        }
        if state.close_task.is_none() {
            state.close_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(200))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.selection_toolbar_menu_hover.close_task = None;
                    if this.selection_toolbar_menu_hover.regions.is_empty() {
                        if this.format_toolbar_owns_hover_menu()
                            || this.inline_format_toolbar_owns_menu()
                        {
                            this.close_context_menu_immediately(cx);
                        } else if matches!(
                            this.context_submenu,
                            Some(ContextMenuKind::Table { .. })
                        ) {
                            this.table_adjustment_menu = TableAdjustmentMenu::default();
                            this.context_submenu = None;
                            this.context_submenu_hovered = false;
                            this.table_size_hover = None;
                            cx.notify();
                        }
                    }
                });
            }));
        }
    }

    fn render_format_toolbar_more_button(
        &self,
        interactive: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let trigger_bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
        let click_bounds = trigger_bounds.clone();
        let button = self.render_format_toolbar_button(
            self.more_formats_menu_label().to_string(),
            None,
            None,
            false,
            interactive,
            cx,
            move |this, keyboard, cx| {
                this.open_selection_toolbar_menu(
                    FormatToolbarEntry::MoreMenu.menu_kind().unwrap(),
                    click_bounds.get(),
                    cx,
                );
                if keyboard
                    && let Some(line) = this.line_format_toolbar_line
                    && this
                        .context_menu
                        .as_ref()
                        .is_some_and(|menu| matches!(menu.kind, ContextMenuKind::FormatMore))
                {
                    this.format_toolbar_menu_origin = Some((
                        this.current_pane_id(),
                        this.active_tab_id.clone(),
                        this.buffer.text().to_owned(),
                        line,
                    ));
                    this.selection_toolbar_menu_hover.close_task = None;
                    cx.notify();
                }
            },
        );
        SelectionToolbarHoverRegion {
            child: div()
                .flex_none()
                .on_children_prepainted(move |bounds: Vec<Bounds<Pixels>>, _, _| {
                    trigger_bounds.set(bounds.first().copied());
                })
                .child(button)
                .into_any_element(),
            editor: cx.entity().clone(),
            region: "more-trigger",
            menu_kind: Some(ContextMenuKind::FormatMore),
        }
        .into_any_element()
    }

    fn render_format_context_menu(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let table_submenu_kind = self
            .context_menu
            .as_ref()
            .and_then(|menu| match &menu.kind {
                ContextMenuKind::Table { .. } => Some(menu.kind.clone()),
                _ => None,
            });
        if table_submenu_kind.is_none() && self.current_image_menu_target().is_some() {
            return self.render_image_context_menu(cx);
        }

        let mut items: Vec<AnyElement> = Vec::new();
        let is_slash_menu = self.slash_menu_start.is_some();
        let selected_index = self.menu_selected_index;
        let mut actionable_index: usize = 0;
        let active_actions = self.active_format_actions();

        if !is_slash_menu {
            for (label, shortcut, action) in [
                (
                    self.format_action_label(FormatMenuAction::Cut),
                    Some(crate::editor::shortcut::hint("secondary-x")),
                    FormatMenuAction::Cut,
                ),
                (
                    self.format_action_label(FormatMenuAction::Copy),
                    Some(crate::editor::shortcut::hint("secondary-c")),
                    FormatMenuAction::Copy,
                ),
                (
                    self.format_action_label(FormatMenuAction::Paste),
                    Some(crate::editor::shortcut::hint("secondary-v")),
                    FormatMenuAction::Paste,
                ),
            ] {
                items.push(self.render_format_context_menu_item_with_hover_behavior(
                    &label,
                    None,
                    shortcut,
                    false,
                    false,
                    FormatMenuHoverBehavior::ClearSubmenu,
                    cx,
                    move |this, _, cx| {
                        this.execute_format_menu_action(action, cx);
                    },
                ));
            }

            items.push(self.render_context_menu_separator());
            items.push(self.render_chat_attachment_item(self.current_file_path.clone(), None, cx));
            items.push(self.render_chat_attachment_item(
                self.current_file_path.clone(),
                Some(self.cursor.selection_range()),
                cx,
            ));

            // Markdown-specific actions below do not apply to plain text or
            // source files.
            if self.active_tab_is_non_markdown_text() {
                return items;
            }

            // Copy the document's text with all markdown syntax markers removed.
            // Operates on the selection when present (still excluding any syntax
            // characters inside it), otherwise on the whole document.
            items.push(self.render_format_context_menu_item_with_hover_behavior(
                self.t(crate::i18n::TextKey::CopyPlainText),
                Some(MENU_COPY_SVG_PATH),
                None,
                false,
                false,
                FormatMenuHoverBehavior::ClearSubmenu,
                cx,
                move |this, _, cx| {
                    this.copy_plain_text_to_clipboard(cx);
                },
            ));

            items.push(self.render_format_context_menu_item_with_hover_behavior(
                crate::i18n::format_markdown_label(self.ui_language),
                Some(MARKDOWN_SVG_PATH),
                None,
                false,
                false,
                FormatMenuHoverBehavior::ClearSubmenu,
                cx,
                move |this, _, cx| {
                    this.close_context_menu(cx);
                    this.format_markdown_selection_or_prompt(cx);
                },
            ));

            items.push(self.render_context_menu_separator());
            items.push(self.render_format_submenu_trigger_item(
                &self.t(crate::i18n::TextKey::Heading).to_string(),
                Some(HEADING_1_SVG_PATH),
                ContextMenuKind::FormatHeading,
                cx,
            ));

            for (label, icon, shortcut, action) in [
                (
                    self.format_action_label(FormatMenuAction::Bold),
                    Some(FMT_BOLD_SVG),
                    Some(crate::editor::shortcut::hint("secondary-b")),
                    FormatMenuAction::Bold,
                ),
                (
                    self.format_action_label(FormatMenuAction::Italic),
                    Some(FMT_ITALIC_SVG),
                    Some(crate::editor::shortcut::hint("secondary-i")),
                    FormatMenuAction::Italic,
                ),
                (
                    self.format_action_label(FormatMenuAction::Strikethrough),
                    Some(FMT_STRIKETHROUGH_SVG),
                    Some(crate::editor::shortcut::hint("secondary-shift-x")),
                    FormatMenuAction::Strikethrough,
                ),
                (
                    self.format_action_label(FormatMenuAction::Underline),
                    Some(FMT_UNDERLINE_SVG),
                    Some(crate::editor::shortcut::hint("secondary-u")),
                    FormatMenuAction::Underline,
                ),
                (
                    self.format_action_label(FormatMenuAction::InlineCode),
                    Some(FMT_INLINE_CODE_SVG),
                    Some(crate::editor::shortcut::hint("secondary-e")),
                    FormatMenuAction::InlineCode,
                ),
            ] {
                let is_active = active_actions.contains(&action);
                items.push(self.render_format_context_menu_item_with_hover_behavior(
                    &label,
                    icon,
                    shortcut,
                    false,
                    is_active,
                    FormatMenuHoverBehavior::ClearSubmenu,
                    cx,
                    move |this, _, cx| {
                        this.execute_format_menu_action(action, cx);
                    },
                ));
            }

            items.push(self.render_context_menu_separator());

            for (label, icon, shortcut, action) in [
                (
                    self.format_action_label(FormatMenuAction::Todo),
                    Some(FMT_TODO_SVG),
                    Some(crate::editor::shortcut::hint("secondary-alt-enter")),
                    FormatMenuAction::Todo,
                ),
                (
                    self.format_action_label(FormatMenuAction::Link),
                    Some(FMT_LINK_SVG),
                    Some(crate::editor::shortcut::hint("secondary-k")),
                    FormatMenuAction::Link,
                ),
            ] {
                let is_active = active_actions.contains(&action);
                items.push(self.render_format_context_menu_item_with_hover_behavior(
                    &label,
                    icon,
                    shortcut,
                    false,
                    is_active,
                    FormatMenuHoverBehavior::ClearSubmenu,
                    cx,
                    move |this, _, cx| {
                        this.execute_format_menu_action(action, cx);
                    },
                ));
            }

            items.push(self.render_context_menu_separator());
            items.push(self.render_format_submenu_trigger_item(
                self.more_formats_menu_label(),
                None,
                ContextMenuKind::FormatMore,
                cx,
            ));
            return items;
        }

        for slash_item in self.slash_menu_matched_items() {
            let is_selected = actionable_index == selected_index;
            let is_active = active_actions.contains(&slash_item.action);
            let action = slash_item.action;
            items.push(self.render_format_context_menu_item(
                &slash_item.label,
                slash_item.icon,
                slash_item.shortcut,
                is_selected,
                is_active,
                cx,
                move |this, _, cx| {
                    this.execute_format_menu_action(action, cx);
                },
            ));
            actionable_index += 1;
        }

        items
    }

    fn render_format_more_context_menu(
        &self,
        toolbar: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let active_actions = self.active_format_actions();
        format_more_actions(toolbar)
            .into_iter()
            .enumerate()
            .map(|(index, (action, icon, shortcut))| {
                let keyboard_menu = toolbar && self.format_toolbar_menu_origin.is_some();
                let item = self.render_format_context_menu_item(
                    &self.format_action_label(action),
                    Some(icon),
                    shortcut,
                    keyboard_menu && self.workspace_menu_selected == Some(index),
                    active_actions.contains(&action)
                        && !(toolbar && action == FormatMenuAction::HorizontalRule),
                    cx,
                    move |this, window, cx| {
                        if this.format_toolbar_menu_origin.is_some() {
                            window.focus(&this.focus_handle);
                        }
                        this.activate_toolbar_format_action(action, cx);
                    },
                );
                if keyboard_menu {
                    div()
                        .id(SharedString::from(format!("format-toolbar-menu-{index}")))
                        .w_full()
                        .on_hover(cx.listener(move |this, hovered, _, cx| {
                            if *hovered && this.workspace_menu_selected != Some(index) {
                                this.workspace_menu_selected = Some(index);
                                cx.notify();
                            }
                        }))
                        .child(item)
                        .into_any_element()
                } else {
                    item
                }
            })
            .collect()
    }

    fn render_wiki_link_context_menu(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut items: Vec<AnyElement> = Vec::new();
        if self
            .active_tab_index()
            .is_some_and(|index| self.tabs[index].is_remote)
        {
            if self.remote_wiki_link_results.is_empty() {
                let key = if self.wiki_link_search_task.is_some() {
                    crate::i18n::TextKey::Searching
                } else {
                    crate::i18n::TextKey::NoMatchingReferenceFiles
                };
                items.push(self.render_context_menu_item(
                    self.t(key),
                    false,
                    cx,
                    |_this, _, _cx| {},
                ));
            } else {
                for (index, resource) in self.remote_wiki_link_results.iter().enumerate() {
                    let label = resource
                        .path
                        .file_name()
                        .map(|name| name.to_string())
                        .unwrap_or_default();
                    items.push(self.render_context_menu_item(
                        &label,
                        index == self.menu_selected_index,
                        cx,
                        move |this, _, cx| {
                            this.menu_selected_index = index;
                            this.confirm_wiki_link_selection(cx);
                        },
                    ));
                }
            }
            return items;
        }
        let ms = &self.styles.context_menu;

        let has_query = !self.wiki_link_query.trim().is_empty();
        let show_loading = if has_query {
            self.wiki_link_search_task.is_some() && self.wiki_link_search_results.is_empty()
        } else {
            self.wiki_link_recent_task.is_some() && self.wiki_link_recent_results.is_empty()
        };
        if show_loading {
            let label = self.t(crate::i18n::TextKey::Searching).to_string();
            items.push(self.render_context_menu_item(&label, false, cx, |_this, _, _cx| {}));
            return items;
        }

        let search_items = if has_query {
            self.wiki_link_search_results
                .iter()
                .map(|result| {
                    let path = &result.path;
                    (
                        path.clone(),
                        path.file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string()),
                        result.file_name_match_indices.clone(),
                    )
                })
                .collect::<Vec<_>>()
        } else {
            self.wiki_link_recent_results
                .iter()
                .map(|candidate| {
                    (
                        candidate.path.clone(),
                        candidate.file_name.clone(),
                        Vec::new(),
                    )
                })
                .collect::<Vec<_>>()
        };

        if search_items.is_empty() {
            let label = if has_query {
                self.t(crate::i18n::TextKey::NoMatchingReferenceFiles)
            } else {
                self.t(crate::i18n::TextKey::NoReferenceFiles)
            };
            items.push(self.render_context_menu_item(label, false, cx, |_this, _, _cx| {}));
            return items;
        }

        for (index, (path, item, highlight_indices)) in search_items.into_iter().enumerate() {
            let is_selected = index == self.menu_selected_index;
            let directory_path = self
                .relative_path_for_path(&path)
                .map(std::path::PathBuf::from)
                .and_then(|relative| {
                    relative
                        .parent()
                        .map(|parent| parent.to_string_lossy().into_owned())
                })
                .filter(|parent| !parent.is_empty() && parent != ".");
            items.push(
                crate::ui::list::list_item(
                    ms.item(),
                    crate::style::ControlState {
                        selected: is_selected,
                        ..Default::default()
                    },
                    self.ui_scale,
                )
                .id(SharedString::from(format!("wiki-link-item-{}", index)))
                .when(
                    self.styles.ui.base_spec.appearance.corners != crate::style::UiCorners::Full,
                    |this| this.w_auto().mx(px(ms.menu_border_width_px)),
                )
                .gap(px(self.scaled(self.styles.sidebar.sidebar_item_gap_px)))
                .child(self.render_wiki_link_menu_indicator(&path, &item))
                .child(self.render_wiki_link_menu_label(
                    &item,
                    &highlight_indices,
                    ms.menu_item_primary_text_color,
                    self.styles.quick_open.quick_open_result_match_text_color,
                ))
                .when_some(directory_path, |this, directory_path| {
                    this.child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(self.scaled(ms.menu_item_font_size_px)))
                            .text_color(ms.menu_item_text_color)
                            .opacity(0.5)
                            .child(directory_path),
                    )
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.menu_selected_index = index;
                        this.confirm_wiki_link_selection(cx);
                    }),
                )
                .into_any_element(),
            );
        }

        items
    }

    fn render_wiki_link_menu_label(
        &self,
        name: &str,
        highlight_indices: &[usize],
        color: gpui::Hsla,
        highlight_color: gpui::Hsla,
    ) -> AnyElement {
        let ss = &self.styles.sidebar;
        let (base, suffix) = split_file_name_for_display(name);
        let base_char_count = base.chars().count();
        let base_highlight_indices = highlight_indices
            .iter()
            .copied()
            .filter(|index| *index < base_char_count)
            .collect::<Vec<_>>();
        let suffix_highlight_indices = highlight_indices
            .iter()
            .filter_map(|index| index.checked_sub(base_char_count))
            .collect::<Vec<_>>();
        div()
            .flex_none()
            .overflow_hidden()
            .flex()
            .gap(px(0.0))
            .items_center()
            .text_size(px(self.scaled(ss.sidebar_item_font_size_px)))
            .text_color(color)
            .child(div().whitespace_nowrap().child(
                crate::editor::quick_open::render_highlighted_text(
                    base,
                    &base_highlight_indices,
                    color,
                    highlight_color,
                    self.scaled(ss.sidebar_item_font_size_px),
                ),
            ))
            .when_some(suffix, |this, suffix| {
                this.child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .opacity(ss.sidebar_item_suffix_opacity)
                        .child(crate::editor::quick_open::render_highlighted_text(
                            suffix,
                            &suffix_highlight_indices,
                            color,
                            highlight_color,
                            self.scaled(ss.sidebar_item_font_size_px),
                        )),
                )
            })
            .into_any_element()
    }

    fn render_wiki_link_menu_indicator(&self, path: &std::path::Path, _name: &str) -> AnyElement {
        let ss = &self.styles.sidebar;

        if let Some(label) = file_kind_badge_text(path) {
            return crate::ui::typography::badge(
                self.styles.sidebar_kind_badge(false),
                self.ui_scale,
            )
            .min_w(px(self.scaled(ss.sidebar_item_badge_min_width_px)))
            .h(px(self.scaled(ss.sidebar_item_badge_height_px)))
            .child(label)
            .into_any_element();
        }

        svg()
            .path(MARKDOWN_SVG_PATH)
            .size(px(self.scaled(ss.sidebar_item_icon_size_px + 4.0)))
            .text_color(ss.sidebar_item_icon_color)
            .into_any_element()
    }

    fn estimated_context_menu_height(&self, item_count: usize) -> f32 {
        let ms = &self.styles.context_menu;
        item_count as f32 * self.scaled(ms.menu_item_height_px)
            + self.scaled(ms.menu_padding_y_px) * 2.0
    }

    /// Height of the anchor row for input-anchored menus (wiki-link and slash).
    /// `menu.position` for these menus is the bottom of the cursor's visual row,
    /// so when the menu opens upward it must be anchored above the top of that row.
    fn context_menu_anchor_height(&self, kind: &ContextMenuKind) -> f32 {
        let input_anchored = matches!(kind, ContextMenuKind::WikiLink)
            || (matches!(kind, ContextMenuKind::Format) && self.slash_menu_start.is_some());
        if !input_anchored {
            return 0.0;
        }
        if matches!(kind, ContextMenuKind::Format)
            && self.layout_dirty
            && let Some(anchor) = self.slash_menu_anchor
        {
            return anchor.row_height;
        }
        let anchor_offset = if matches!(kind, ContextMenuKind::Format) {
            self.slash_menu_start.unwrap_or(self.cursor.offset)
        } else {
            self.cursor.offset
        };
        if self.table_cell_for_offset(anchor_offset).is_some()
            && let Some(geometry) = self.table_cursor_paint_bounds
            && geometry.offset == anchor_offset
        {
            return f32::from(geometry.paint_bounds.size.height)
                / self.styles.cursor.cursor_height_factor.clamp(0.1, 1.0);
        }
        let (line, _) = self.buffer.offset_to_line_col(anchor_offset);
        self.visual_row_vertical_bounds_for_offset(anchor_offset)
            .map(|(top, bottom)| bottom - top)
            .unwrap_or_else(|| self.visual_height_for_line(line))
    }

    fn context_menu_panel_layout(
        &self,
        position: Point<Pixels>,
        width: f32,
        estimated_menu_height: f32,
    ) -> ContextMenuPanelLayout {
        self.context_menu_panel_layout_with_anchor(position, width, estimated_menu_height, 0.0)
    }

    fn context_menu_panel_layout_with_anchor(
        &self,
        position: Point<Pixels>,
        width: f32,
        estimated_menu_height: f32,
        anchor_height: f32,
    ) -> ContextMenuPanelLayout {
        let border_w = self.styles.window.window_border_width_px;
        context_menu_panel_layout_geometry(
            f32::from(position.x) - border_w,
            f32::from(position.y) - border_w,
            width,
            estimated_menu_height,
            anchor_height,
            self.last_window_width - 2.0 * border_w,
            self.last_window_height - 2.0 * border_w,
            self.scaled(self.styles.context_menu.menu_max_height_margin_px)
                .max(4.0),
            self.scaled(100.0),
        )
    }

    fn context_menu_layout_top(&self, layout: ContextMenuPanelLayout, panel_height: f32) -> f32 {
        if let Some(bottom_anchor) = layout.bottom_anchor {
            layout.overlay_height - bottom_anchor - panel_height
        } else {
            layout.estimated_top
        }
    }

    fn context_menu_overlay_coordinates(&self, position: Point<Pixels>) -> (f32, f32) {
        let border_w = self.styles.window.window_border_width_px;
        (
            f32::from(position.x) - border_w,
            f32::from(position.y) - border_w,
        )
    }

    fn triangle_sign(point: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
        (point.0 - b.0) * (a.1 - b.1) - (a.0 - b.0) * (point.1 - b.1)
    }

    fn point_in_triangle(
        &self,
        point: (f32, f32),
        a: (f32, f32),
        b: (f32, f32),
        c: (f32, f32),
    ) -> bool {
        let d1 = Self::triangle_sign(point, a, b);
        let d2 = Self::triangle_sign(point, b, c);
        let d3 = Self::triangle_sign(point, c, a);
        let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
        let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
        !(has_neg && has_pos)
    }

    fn format_submenu_layout(
        &self,
        menu: &ContextMenu,
        submenu_kind: &ContextMenuKind,
    ) -> Option<ContextMenuPanelLayout> {
        if !matches!(
            menu.kind,
            ContextMenuKind::Format | ContextMenuKind::Table { .. }
        ) || !self.can_render_format_submenu()
        {
            return None;
        }

        let ms = &self.styles.context_menu;
        let main_menu_width = self.scaled(ms.menu_format_width_px);
        let main_menu_height = self.format_main_menu_height();
        let submenu_width = self.scaled(if matches!(submenu_kind, ContextMenuKind::Table { .. }) {
            TABLE_CONTEXT_MENU_WIDTH_PX
        } else {
            ms.menu_format_width_px
        });
        let submenu_height = self.format_submenu_height(submenu_kind);
        let submenu_gap = self.scaled(ms.menu_submenu_gap_px);
        let main_layout =
            self.context_menu_panel_layout(menu.position, main_menu_width, main_menu_height);
        let main_visible_height = main_menu_height.min(main_layout.max_height);
        let submenu_visible_height = submenu_height
            .min((main_layout.overlay_height - 2.0 * main_layout.margin).max(self.scaled(100.0)));
        let main_menu_top = self
            .format_context_menu_bounds
            .get()
            .map(|bounds| self.context_menu_overlay_coordinates(bounds.origin).1)
            .unwrap_or_else(|| self.context_menu_layout_top(main_layout, main_visible_height));
        let main_menu_bottom = self
            .format_context_menu_bounds
            .get()
            .map(|bounds| {
                self.context_menu_overlay_coordinates(bounds.bottom_left())
                    .1
            })
            .unwrap_or(main_menu_top + main_visible_height);
        let item_height = self.scaled(ms.menu_item_height_px);
        let padding_y = self.scaled(ms.menu_padding_y_px);
        let separator_height = self.context_menu_separator_block_height();
        let heading_trigger_top = main_menu_top
            + padding_y
            + item_height * 4.0
            + separator_height
            + if self.current_file_path.is_some() {
                item_height * 2.0 + separator_height
            } else {
                0.0
            }
            + separator_height;
        let table_trigger_top = heading_trigger_top + item_height;
        let measured_trigger = match submenu_kind {
            ContextMenuKind::FormatHeading => self.format_heading_trigger_bounds.get(),
            ContextMenuKind::FormatMore => self.format_more_trigger_bounds.get(),
            _ => None,
        };
        let right_space = main_layout.overlay_width
            - (main_layout.left + main_menu_width)
            - submenu_gap
            - main_layout.margin;
        let submenu_left = if right_space >= submenu_width {
            main_layout.left + main_menu_width + submenu_gap
        } else {
            (main_layout.left - submenu_width - submenu_gap).max(main_layout.margin)
        };
        let align_bottom = matches!(submenu_kind, ContextMenuKind::FormatMore);
        let desired_top = if align_bottom {
            main_menu_bottom - submenu_visible_height
        } else if let Some(bounds) = measured_trigger {
            let (_, trigger_top) = self.context_menu_overlay_coordinates(bounds.origin);
            let trigger_bottom = trigger_top + f32::from(bounds.size.height);
            aligned_submenu_top(
                trigger_top,
                trigger_bottom,
                submenu_visible_height,
                main_layout.overlay_height,
                main_layout.margin,
            )
        } else {
            match submenu_kind {
                ContextMenuKind::FormatHeading => heading_trigger_top,
                ContextMenuKind::Table { .. } => table_trigger_top,
                ContextMenuKind::FormatMore => main_menu_bottom - submenu_visible_height,
                _ => main_menu_bottom - submenu_visible_height,
            }
        };
        let submenu_top = desired_top.clamp(
            main_layout.margin,
            (main_layout.overlay_height - main_layout.margin - submenu_visible_height)
                .max(main_layout.margin),
        );

        Some(ContextMenuPanelLayout {
            left: submenu_left,
            estimated_top: submenu_top,
            max_height: if align_bottom {
                (main_menu_bottom - main_layout.margin).max(1.0)
            } else {
                (main_layout.overlay_height - 2.0 * main_layout.margin).max(self.scaled(100.0))
            },
            bottom_anchor: align_bottom.then_some(main_layout.overlay_height - main_menu_bottom),
            overlay_width: main_layout.overlay_width,
            overlay_height: main_layout.overlay_height,
            margin: main_layout.margin,
        })
    }

    fn should_preserve_format_submenu(&self, cursor_position: Point<Pixels>) -> bool {
        let Some(menu) = &self.context_menu else {
            return false;
        };
        if !matches!(
            menu.kind,
            ContextMenuKind::Format | ContextMenuKind::Table { .. }
        ) || self.context_submenu.is_none()
        {
            return false;
        }

        let Some(aim) = self.context_submenu_aim else {
            return false;
        };
        let Some(submenu_kind) = self.context_submenu.as_ref() else {
            return false;
        };
        let Some(submenu_layout) = self.format_submenu_layout(menu, submenu_kind) else {
            return false;
        };

        let submenu_width = self.scaled(if matches!(submenu_kind, ContextMenuKind::Table { .. }) {
            TABLE_CONTEXT_MENU_WIDTH_PX
        } else {
            self.styles.context_menu.menu_format_width_px
        });
        let submenu_height = self
            .format_submenu_height(submenu_kind)
            .min(submenu_layout.max_height);
        let submenu_top = self.context_menu_layout_top(submenu_layout, submenu_height);
        let (origin_x, origin_y) = self.context_menu_overlay_coordinates(aim.origin);
        let (cursor_x, cursor_y) = self.context_menu_overlay_coordinates(cursor_position);
        let submenu_on_right = submenu_layout.left >= origin_x;
        let submenu_edge_x = if submenu_on_right {
            submenu_layout.left
        } else {
            submenu_layout.left + submenu_width
        };

        if cursor_x < origin_x.min(submenu_edge_x) - 1.0
            || cursor_x > origin_x.max(submenu_edge_x) + 1.0
        {
            return false;
        }

        self.point_in_triangle(
            (cursor_x, cursor_y),
            (origin_x, origin_y),
            (submenu_edge_x, submenu_top),
            (submenu_edge_x, submenu_top + submenu_height),
        )
    }

    fn render_context_menu_panel(
        &self,
        panel_id: &'static str,
        layout: ContextMenuPanelLayout,
        width: f32,
        items: Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ms = &self.styles.context_menu;
        let table_resize_panel = panel_id == "table-cells-popup"
            || self
                .context_menu
                .as_ref()
                .is_some_and(|menu| matches!(menu.kind, ContextMenuKind::TableResize { .. }));
        let fixed_corner_padding = !table_resize_panel
            && self.styles.ui.base_spec.appearance.corners == crate::style::UiCorners::Full;
        let resource_menu = self.context_menu.as_ref().is_some_and(|menu| {
            matches!(
                menu.kind,
                ContextMenuKind::FileTreeResource { .. }
                    | ContextMenuKind::SidebarStarred { .. }
                    | ContextMenuKind::Tab { .. }
            )
        });
        let tracked_scroll = if self.generic_menu_active() && panel_id == "context-menu" {
            Some(&self.generic_menu.main_scroll)
        } else if self.generic_menu_active() && panel_id == "context-submenu" {
            Some(&self.generic_menu.submenu_scroll)
        } else if panel_id == "context-menu"
            && self.context_menu.as_ref().is_some_and(|menu| {
                workspace_menu_actions(&menu.kind, self).is_some()
                    || resource_menu
                    || matches!(
                        menu.kind,
                        ContextMenuKind::FrontMatterType { .. } | ContextMenuKind::Pdf { .. }
                    )
            })
        {
            Some(&self.workspace_menu_scroll)
        } else if panel_id == "context-submenu"
            && resource_menu
            && matches!(self.context_submenu, Some(ContextMenuKind::Export { .. }))
        {
            Some(&self.resource_export_scroll)
        } else {
            None
        };

        let mut surface = ms.surface();
        surface.radius_px = self.scaled(surface.radius_px);
        let mut menu_div = crate::ui::surface::surface(&surface, 1.0)
            .id(panel_id)
            .debug_selector(move || panel_id.into())
            .absolute()
            .left(px(layout.left))
            .w(px(width))
            .max_h(px(layout.max_height))
            .opacity(self.context_menu_opacity.clamp(0.0, 1.0))
            // Occlude so hovering a menu item does not also hover the sidebar /
            // file-tree item painted underneath the menu.
            .occlude()
            .when(table_resize_panel, |this| {
                if panel_id == "table-cells-popup" {
                    this.overflow_y_scroll()
                } else {
                    this.overflow_hidden()
                }
            })
            .when(!table_resize_panel && !fixed_corner_padding, |this| {
                this.overflow_y_scroll()
                    .py(px(self.scaled(ms.menu_padding_y_px)))
            })
            .when_some(
                tracked_scroll.filter(|_| !fixed_corner_padding),
                |this, scroll| this.track_scroll(scroll),
            )
            .when(fixed_corner_padding, |this| {
                this.overflow_hidden()
                    .flex()
                    .flex_col()
                    .py(px(self.scaled(ms.menu_padding_y_px)))
            });

        if let Some(bottom_anchor) = layout.bottom_anchor {
            menu_div = menu_div.bottom(px(bottom_anchor));
        } else {
            menu_div = menu_div.top(px(layout.estimated_top));
        }

        let menu_div = if fixed_corner_padding {
            menu_div.child(
                crate::ui::surface::menu_scroll_area(SharedString::from(format!(
                    "{panel_id}-scroll"
                )))
                .when_some(tracked_scroll, |this, scroll| this.track_scroll(scroll))
                .children(items),
            )
        } else {
            menu_div.children(items)
        };
        let menu_div = menu_div
            .cursor(CursorStyle::Arrow)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_this, _event, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|_this, _event, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(|_this, _event, _window, cx| {
                cx.stop_propagation();
            }))
            .on_scroll_wheel(cx.listener(|_this, _event, _window, cx| {
                cx.stop_propagation();
            }));

        let menu_div = if !self.format_toolbar_owns_hover_menu()
            && self
                .context_menu
                .as_ref()
                .is_some_and(|menu| matches!(menu.kind, ContextMenuKind::TableResize { .. }))
        {
            menu_div.on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                if !*hovered {
                    this.close_context_menu(cx);
                }
            }))
        } else {
            menu_div
        };
        let is_table_panel = (panel_id == "context-submenu"
            && matches!(self.context_submenu, Some(ContextMenuKind::Table { .. })))
            || (panel_id == "context-menu"
                && self.format_toolbar_owns_hover_menu()
                && matches!(
                    self.context_menu.as_ref().map(|menu| &menu.kind),
                    Some(ContextMenuKind::Table { .. })
                ));
        if self.format_toolbar_owns_hover_menu()
            || self.inline_format_toolbar_owns_menu()
            || is_table_panel
            || panel_id == "table-cells-popup"
        {
            return SelectionToolbarHoverRegion {
                child: menu_div.into_any_element(),
                editor: cx.entity().clone(),
                region: if is_table_panel {
                    "table-adjustment-menu"
                } else {
                    panel_id
                },
                menu_kind: None,
            }
            .into_any_element();
        }

        if panel_id == "context-menu" {
            let measured_bounds = self.format_context_menu_bounds.clone();
            return div()
                .absolute()
                .size_full()
                .on_children_prepainted(move |bounds: Vec<Bounds<Pixels>>, _, _| {
                    measured_bounds.set(bounds.first().copied());
                })
                .child(menu_div)
                .into_any_element();
        }

        let menu_div = if panel_id == "context-submenu" {
            menu_div.on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                if *hovered {
                    this.context_submenu_hovered = true;
                    return;
                }

                if this.context_submenu_hovered && this.context_submenu.is_some() {
                    this.context_submenu = None;
                    this.context_submenu_aim = None;
                    this.context_submenu_hovered = false;
                    cx.notify();
                }
            }))
        } else {
            menu_div
        };

        menu_div.into_any_element()
    }

    fn can_render_format_submenu(&self) -> bool {
        let table_context = self
            .context_menu
            .as_ref()
            .is_some_and(|menu| matches!(menu.kind, ContextMenuKind::Table { .. }));
        self.slash_menu_start.is_none()
            && (table_context || self.current_image_menu_target().is_none())
    }

    fn context_menu_separator_block_height(&self) -> f32 {
        let ms = &self.styles.context_menu;
        self.scaled(ms.menu_separator_height_px + ms.menu_separator_margin_y_px * 2.0)
    }

    fn format_main_menu_height(&self) -> f32 {
        let ms = &self.styles.context_menu;
        let item_height = self.scaled(ms.menu_item_height_px);
        let padding = self.scaled(ms.menu_padding_y_px) * 2.0;
        let separator_height = self.context_menu_separator_block_height();
        let chat_rows = 2.0;
        let separator_count = 4.0;
        padding
            + item_height * (3.0 + chat_rows + 5.0 + 2.0 + 1.0)
            + separator_height * separator_count
    }

    fn format_more_menu_height(&self) -> f32 {
        let ms = &self.styles.context_menu;
        let item_height = self.scaled(ms.menu_item_height_px);
        let padding = self.scaled(ms.menu_padding_y_px) * 2.0;
        let separator_height = self.context_menu_separator_block_height();
        padding + item_height * (7 + context_more_actions().len()) as f32 + separator_height * 2.0
    }

    fn format_heading_menu_height(&self) -> f32 {
        let ms = &self.styles.context_menu;
        let item_height = self.scaled(ms.menu_item_height_px);
        let padding = self.scaled(ms.menu_padding_y_px) * 2.0;
        padding + item_height * 7.0
    }

    fn table_context_menu_height(&self, is_front_matter: bool) -> f32 {
        let (items, separators) = TableMenuLayout::new(is_front_matter).counts();
        self.scaled(self.styles.context_menu.menu_padding_y_px) * 2.0
            + self.scaled(self.styles.context_menu.menu_item_height_px) * items as f32
            + self.context_menu_separator_block_height() * separators as f32
    }

    fn format_submenu_height(&self, submenu_kind: &ContextMenuKind) -> f32 {
        match submenu_kind {
            ContextMenuKind::Export { .. } => {
                self.scaled(self.styles.context_menu.menu_padding_y_px) * 2.0
                    + self.scaled(self.styles.context_menu.menu_item_height_px) * 10.0
            }
            ContextMenuKind::FormatHeading => self.format_heading_menu_height(),
            ContextMenuKind::FormatMore => self.format_more_menu_height(),
            ContextMenuKind::TableBorder {
                table_start_line, ..
            } => self.table_context_menu_height(self.block_is_front_matter(*table_start_line)),
            ContextMenuKind::Table {
                table_start_line, ..
            } => self.table_context_menu_height(self.block_is_front_matter(*table_start_line)),
            _ => self.format_more_menu_height(),
        }
    }

    fn tab_menu_rows(&self, tab_id: &str) -> Vec<TabMenuRow> {
        let Some(tab) = self.all_tabs().find(|tab| tab.id == tab_id) else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        macro_rules! row {
            ($action:expr, $label:expr) => {
                rows.push(TabMenuRow {
                    action: Some($action),
                    label: $label.to_string(),
                })
            };
        }
        macro_rules! separator {
            () => {
                rows.push(TabMenuRow {
                    action: None,
                    label: String::new(),
                })
            };
        }
        use crate::i18n::TextKey;
        row!(TabMenuAction::Close, self.t(TextKey::Close));
        row!(TabMenuAction::CloseOthers, self.t(TextKey::CloseOthers));
        row!(TabMenuAction::CloseLeft, self.t(TextKey::CloseLeft));
        row!(TabMenuAction::CloseRight, self.t(TextKey::CloseRight));
        separator!();
        row!(TabMenuAction::CloseSaved, self.t(TextKey::CloseSaved));
        separator!();
        row!(
            TabMenuAction::Pin(tab.is_pinned),
            self.t(if tab.is_pinned {
                TextKey::UnpinTab
            } else {
                TextKey::PinTab
            })
        );
        if let Some(source) = self.pane_id_for_tab(tab_id) {
            separator!();
            for (direction, key) in [
                (SplitDirection::Left, TextKey::SplitTabLeft),
                (SplitDirection::Right, TextKey::SplitTabRight),
                (SplitDirection::Up, TextKey::SplitTabUp),
                (SplitDirection::Down, TextKey::SplitTabDown),
            ] {
                row!(TabMenuAction::Split(source, direction), self.t(key));
            }
            let targets = self
                .pane_layout
                .leaf_ids()
                .into_iter()
                .enumerate()
                .filter(|(_, pane)| *pane != source)
                .collect::<Vec<_>>();
            if !targets.is_empty() {
                separator!();
                for (index, pane) in targets {
                    row!(
                        TabMenuAction::Move(pane),
                        crate::i18n::move_tab_to_pane_label(self.ui_language, index + 1)
                    );
                }
            }
        }
        let resource = tab
            .remote
            .as_ref()
            .and_then(|remote| remote.resource.clone())
            .or_else(|| tab.path.as_deref().map(moeka_fs::path::ResourcePath::local));
        let generation = self.remote_generation;
        if tab.kind == TabKind::Editor {
            if let Some(resource) = resource.as_ref() {
                row!(
                    TabMenuAction::Chat(resource.clone(), generation),
                    crate::i18n::add_file_to_chat_label(self.ui_language)
                );
            } else {
                rows.push(TabMenuRow {
                    action: None,
                    label: crate::i18n::add_file_to_chat_label(self.ui_language).to_string(),
                });
            }
        }
        if tab.kind == TabKind::Editor
            && tab
                .file_kind
                .as_ref()
                .is_some_and(FileKind::supports_text_buffer)
        {
            separator!();
            row!(
                TabMenuAction::Export(resource.clone(), generation),
                self.t(TextKey::Export)
            );
        }
        let Some(resource) = resource else {
            return rows;
        };
        separator!();
        row!(
            TabMenuAction::RevealTree(resource.clone(), generation),
            self.t(TextKey::RevealInFileTree)
        );
        if let Ok(path) = resource.local_path() {
            row!(
                TabMenuAction::RevealNative(path),
                self.t(TextKey::RevealInFinder)
            );
        }
        separator!();
        for relative in [true, false] {
            row!(
                TabMenuAction::CopyPath(resource.clone(), relative),
                self.t(if relative {
                    TextKey::CopyRelativePath
                } else {
                    TextKey::CopyPath
                })
            );
        }
        rows
    }

    fn activate_tab_menu_action(
        &mut self,
        tab_id: &str,
        action: &TabMenuAction,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .tab_menu_rows(tab_id)
            .iter()
            .any(|row| row.action.as_ref() == Some(action))
        {
            self.notify_error(self.t(crate::i18n::TextKey::Unavailable).to_owned(), cx);
            return;
        }
        self.close_context_menu(cx);
        match action {
            TabMenuAction::Close => self.request_close_tab(tab_id, cx),
            TabMenuAction::CloseOthers => self.close_other_tabs(tab_id, cx),
            TabMenuAction::CloseLeft => self.close_left_tabs(tab_id, cx),
            TabMenuAction::CloseRight => self.close_right_tabs(tab_id, cx),
            TabMenuAction::CloseSaved => self.close_saved_tabs(cx),
            TabMenuAction::Pin(_) => self.toggle_pin_tab(tab_id, cx),
            TabMenuAction::Split(pane, direction) => {
                self.split_pane_with_tab(*pane, *direction, tab_id, cx)
            }
            TabMenuAction::Move(pane) => self.move_tab_to_pane(tab_id, *pane, None, cx),
            TabMenuAction::Chat(resource, generation) => {
                if self.validate_resource_menu(resource, *generation, cx) {
                    self.add_resources_to_chat(vec![resource.clone()], cx);
                }
            }
            TabMenuAction::RevealTree(resource, generation) => {
                if self.validate_resource_menu(resource, *generation, cx) {
                    self.reveal_resource_in_tree(resource.clone(), cx);
                }
            }
            TabMenuAction::RevealNative(path) => self.reveal_in_file_manager(path, cx),
            TabMenuAction::CopyPath(resource, relative) => {
                self.copy_text_to_clipboard(self.resource_path_text(resource, *relative), cx);
            }
            TabMenuAction::Export(..) => {}
        }
    }

    fn render_tab_context_menu(&self, tab_id: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        self.tab_menu_rows(tab_id)
            .into_iter()
            .map(|row| {
                let Some(action) = row.action else {
                    return if row.label.is_empty() {
                        self.render_context_menu_separator()
                    } else {
                        self.render_chat_attachment_item(None, None, cx)
                    };
                };
                if matches!(action, TabMenuAction::Export(..)) {
                    return self.render_format_submenu_trigger_item_with_selection(
                        &row.label,
                        None,
                        ContextMenuKind::Export {
                            source: ExportMenuSource::Tab(tab_id.to_string()),
                        },
                        Some(MenuItemBehavior::Tab(action)),
                        cx,
                    );
                }
                let target = action.pane_target();
                let tab_id = tab_id.to_string();
                let behavior = MenuItemBehavior::Tab(action.clone());
                let item = self.render_context_menu_item_with_behavior(
                    &row.label,
                    false,
                    behavior,
                    cx,
                    move |this, window, cx| {
                        this.activate_tab_menu_action(&tab_id, &action, window, cx);
                    },
                );
                if let Some(target) = target {
                    self.render_context_menu_pane_item(&row.label, target, item, cx)
                } else {
                    item
                }
            })
            .collect()
    }

    fn render_export_context_submenu(
        &self,
        source: &ExportMenuSource,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let resource_menu = self.context_menu.as_ref().is_some_and(|menu| {
            matches!(
                (&menu.kind, source),
                (
                    ContextMenuKind::FileTreeResource { resource, .. },
                    ExportMenuSource::Resource(source)
                ) if resource == source
            ) || matches!(
                (&menu.kind, source),
                (ContextMenuKind::Tab { tab_id }, ExportMenuSource::Tab(source)) if tab_id == source
            ) || matches!(
                (&menu.kind, source),
                (ContextMenuKind::SidebarStarred { path }, ExportMenuSource::Resource(source))
                    if *source == moeka_fs::path::ResourcePath::local(path)
            )
        });
        let tab_selection = match (&self.context_menu, source) {
            (
                Some(ContextMenu {
                    kind: ContextMenuKind::Tab { tab_id },
                    ..
                }),
                ExportMenuSource::Tab(source),
            ) if tab_id == source => Some(self.tab_menu_selected.clone()),
            _ => None,
        };
        let resource_selection = match (&self.context_menu, source) {
            (
                Some(ContextMenu {
                    kind:
                        kind @ (ContextMenuKind::FileTreeResource { .. }
                        | ContextMenuKind::SidebarStarred { .. }),
                    ..
                }),
                ExportMenuSource::Resource(_),
            ) if resource_menu => Some((kind.clone(), self.resource_menu_selected.clone())),
            _ => None,
        };
        export_menu_options()
            .into_iter()
            .enumerate()
            .map(|(index, option)| {
                let source = source.clone();
                let tab_selection = tab_selection.clone();
                let resource_selection = resource_selection.clone();
                let label = if option.target == super::export::ExportTarget::Clipboard {
                    format!(
                        "{}\n({})",
                        option.label,
                        self.t(crate::i18n::TextKey::CopyToClipboard)
                    )
                } else {
                    option.label.to_string()
                };
                self.render_context_menu_item_with_icon_behavior(
                    &label,
                    option.icon,
                    false,
                    if resource_menu {
                        MenuItemBehavior::ResourceExport(index)
                    } else {
                        MenuItemBehavior::PreserveExport
                    },
                    cx,
                    move |this, _, cx| {
                        if let (Some(expected), ExportMenuSource::Tab(tab_id)) =
                            (&tab_selection, &source)
                            && !expected.as_ref().is_some_and(|action| {
                                matches!(action, TabMenuAction::Export(..))
                                    && this
                                        .tab_menu_rows(tab_id)
                                        .iter()
                                        .any(|row| row.action.as_ref() == Some(action))
                            })
                        {
                            this.notify_error(
                                this.t(crate::i18n::TextKey::Unavailable).to_owned(),
                                cx,
                            );
                            return;
                        }
                        if let Some((kind, expected)) = &resource_selection {
                            let Some(entry) = expected.as_ref() else {
                                this.notify_error(
                                    this.t(crate::i18n::TextKey::Unavailable).to_owned(),
                                    cx,
                                );
                                return;
                            };
                            if !this.resource_menu_rows_for_kind(kind).is_some_and(|rows| {
                                rows.iter().any(|row| row.entry.as_ref() == Some(entry))
                            }) {
                                this.report_changed_resource_menu(entry, cx);
                                return;
                            }
                            if !this.validate_resource_menu(&entry.resource, entry.generation, cx) {
                                return;
                            }
                        }
                        this.activate_export_menu_option(&source, option, cx);
                    },
                )
            })
            .collect()
    }

    fn activate_export_menu_option(
        &mut self,
        source: &ExportMenuSource,
        option: ExportMenuOption,
        cx: &mut Context<Self>,
    ) {
        if let ExportMenuSource::Tab(tab_id) = source
            && !self
                .tab_menu_rows(tab_id)
                .iter()
                .any(|row| matches!(row.action, Some(TabMenuAction::Export(..))))
        {
            self.notify_error(self.t(crate::i18n::TextKey::Unavailable).to_owned(), cx);
            return;
        }
        self.close_context_menu(cx);
        match source {
            ExportMenuSource::Resource(path) => {
                self.export_resource(path.clone(), option.format, option.target, cx)
            }
            ExportMenuSource::Tab(tab_id) => {
                self.export_tab(tab_id, option.format, option.target, cx)
            }
        }
    }

    fn export_submenu_layout(
        &self,
        main_layout: ContextMenuPanelLayout,
        main_menu_width: f32,
        submenu_width: f32,
        submenu_height: f32,
    ) -> ContextMenuPanelLayout {
        let gap = self.scaled(self.styles.context_menu.menu_submenu_gap_px);
        let right_space = main_layout.overlay_width
            - (main_layout.left + main_menu_width)
            - gap
            - main_layout.margin;
        let left = if right_space >= submenu_width {
            main_layout.left + main_menu_width + gap
        } else {
            (main_layout.left - submenu_width - gap).max(main_layout.margin)
        };
        let visible_height = submenu_height
            .min((main_layout.overlay_height - 2.0 * main_layout.margin).max(self.scaled(100.0)));
        let desired_top = self
            .export_trigger_bounds
            .get()
            .map(|bounds| {
                let (_, trigger_top) = self.context_menu_overlay_coordinates(bounds.origin);
                aligned_submenu_top(
                    trigger_top,
                    trigger_top + f32::from(bounds.size.height),
                    visible_height,
                    main_layout.overlay_height,
                    main_layout.margin,
                )
            })
            .unwrap_or(main_layout.estimated_top);
        let estimated_top = desired_top.clamp(
            main_layout.margin,
            (main_layout.overlay_height - main_layout.margin - visible_height)
                .max(main_layout.margin),
        );

        ContextMenuPanelLayout {
            left,
            estimated_top,
            max_height: (main_layout.overlay_height - 2.0 * main_layout.margin)
                .max(self.scaled(100.0)),
            bottom_anchor: None,
            overlay_width: main_layout.overlay_width,
            overlay_height: main_layout.overlay_height,
            margin: main_layout.margin,
        }
    }

    fn render_table_context_submenu(
        &self,
        table_start_line: usize,
        row: usize,
        col: usize,
        border_axis: Option<bool>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let border = border_axis.and_then(|is_column| {
            self.table_handles.selection.as_ref().filter(|selection| {
                selection.table_start_line == table_start_line
                    && selection.is_column == is_column
                    && selection.contains(if is_column { col } else { row })
            })
        });
        let selection = self
            .table_cell_selection
            .as_ref()
            .filter(|selection| selection.contains(table_start_line, row, col));
        let (first_row, last_row, first_column, last_column) = selection
            .map(|selection| selection.insertion_edges())
            .unwrap_or((row, row, col, col));
        let selected_rows = selection
            .map(|selection| selection.rows.clone().collect::<Vec<_>>())
            .unwrap_or_else(|| vec![row]);
        let selected_columns = selection
            .map(|selection| selection.columns.clone().collect::<Vec<_>>())
            .unwrap_or_else(|| vec![col]);
        let is_front_matter = self
            .decorations
            .get(table_start_line)
            .and_then(|dec| dec.table_info.as_ref())
            .is_some_and(|info| info.is_front_matter);
        let target = if let Some(is_column) = border_axis {
            TableMenuSelection::for_border(
                table_start_line,
                is_column,
                if is_column { col } else { row },
                border,
                is_front_matter,
            )
        } else {
            TableMenuSelection {
                table: table_start_line,
                rows: selected_rows,
                columns: selected_columns,
                first_row,
                last_row,
                first_column,
                last_column,
                is_front_matter,
                border_axis: None,
            }
        };
        let mut items = self.render_table_structure_menu(target, cx);
        items.push(self.render_context_menu_separator());
        items.extend(self.render_table_cells_context_menu(
            table_start_line,
            row,
            col,
            border_axis,
            cx,
        ));
        items
    }

    fn render_table_size_picker(
        &self,
        table_start_line: usize,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        const MAX_ROWS: usize = crate::table_ops::TABLE_SIZE_PICKER_MAX_ROWS;
        const MAX_COLUMNS: usize = crate::table_ops::TABLE_SIZE_PICKER_MAX_COLUMNS;

        let (current_rows, current_columns) = self
            .table_lines_for_block(table_start_line)
            .map(|(_, _, lines)| {
                let model = crate::table_ops::parse_table_block(&lines);
                (model.data_rows.len().max(1), model.col_count.max(1))
            })
            .unwrap_or((1, 1));
        let (hover_rows, hover_columns) = self
            .table_size_hover
            .unwrap_or((current_rows.min(MAX_ROWS), current_columns.min(MAX_COLUMNS)));
        let ms = &self.styles.context_menu;
        let grid_style = self.styles.table_size_grid();
        let gap = self.scaled(grid_style.gap_px);
        let padding = self.scaled(ms.menu_padding_y_px);
        let mut rows = Vec::with_capacity(MAX_ROWS);

        for row in 1..=MAX_ROWS {
            let mut cells = Vec::with_capacity(MAX_COLUMNS);
            for column in 1..=MAX_COLUMNS {
                let hovered = row <= hover_rows && column <= hover_columns;
                let currently_covered = row <= current_rows && column <= current_columns;
                let cell = crate::ui::list::selection_grid_cell(
                    grid_style,
                    currently_covered,
                    false,
                    self.ui_scale,
                )
                .id(SharedString::from(format!(
                    "table-size-{table_start_line}-{row}-{column}"
                )))
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered && this.table_size_hover != Some((row, column)) {
                        this.table_size_hover = Some((row, column));
                        cx.notify();
                    }
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        this.table_resize(table_start_line, row, column, cx);
                    }),
                );
                cells.push(crate::ui::motion::transition(
                    ("table-grid-hover", row * MAX_COLUMNS + column),
                    cell,
                    if hovered { 1.0 } else { 0.0 },
                    None,
                    self.styles
                        .ui
                        .spec
                        .motion_duration(self.styles.ui.spec.hover_motion_duration),
                    self.styles.ui.spec.easing,
                    move |cell, progress| {
                        cell.bg(gpui::interpolate_color(
                            if currently_covered {
                                grid_style.current
                            } else {
                                gpui::transparent_black()
                            },
                            if currently_covered {
                                grid_style.overlap
                            } else {
                                grid_style.hover
                            },
                            progress,
                        ))
                        .border_color(gpui::interpolate_color(
                            if currently_covered {
                                grid_style.active_border
                            } else {
                                grid_style.border
                            },
                            grid_style.active_border,
                            progress,
                        ))
                    },
                ));
            }
            rows.push(div().flex().gap(px(gap)).children(cells));
        }

        vec![
            div()
                .p(px(padding))
                .flex()
                .flex_col()
                .gap(px(gap))
                .child(
                    div()
                        .h(px(self.scaled(ms.menu_item_height_px) - padding))
                        .flex()
                        .items_center()
                        .text_size(px(self.scaled(ms.menu_item_font_size_px)))
                        .text_color(ms.menu_item_primary_text_color)
                        .child(format!("{} × {}", hover_columns, hover_rows)),
                )
                .children(rows)
                .into_any_element(),
        ]
    }

    pub(crate) fn render_context_menu(
        &self,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(menu) = &self.context_menu else {
            return div().into_any_element();
        };
        self.generic_menu.main.borrow_mut().clear();
        self.generic_menu.submenu.borrow_mut().clear();
        self.generic_menu.main_row.set(0);
        self.generic_menu.submenu_row.set(0);
        self.generic_menu.rendering_submenu.set(false);

        let (items, width) = match &menu.kind {
            ContextMenuKind::SidebarSettings
            | ContextMenuKind::AddWorkspace
            | ContextMenuKind::SidebarCreate
            | ContextMenuKind::RemoteCreate { .. }
            | ContextMenuKind::TerminalTabCreate
            | ContextMenuKind::Terminal { .. }
            | ContextMenuKind::Image { .. }
            | ContextMenuKind::SidebarSort { .. } => {
                let mut items = Vec::new();
                for (index, action) in workspace_menu_actions(&menu.kind, self)
                    .expect("workspace menu kind")
                    .into_iter()
                    .enumerate()
                {
                    if matches!(
                        action,
                        WorkspaceMenuAction::FileListDisplay(FileListDisplayMode::Title)
                    ) || (matches!(menu.kind, ContextMenuKind::Terminal { .. })
                        && (index == 4 || index == 8))
                    {
                        items.push(self.render_context_menu_separator());
                    }
                    let label = action.label(self);
                    let icon = action.icon();
                    let checked = action.checked(self);
                    let pane_target = action.pane_target();
                    let terminal_action = matches!(
                        action,
                        WorkspaceMenuAction::TerminalCommand(..)
                            | WorkspaceMenuAction::SplitTab(..)
                            | WorkspaceMenuAction::MoveTab(..)
                    );
                    let handler =
                        move |this: &mut EditorView,
                              window: &mut Window,
                              cx: &mut Context<EditorView>| {
                            action.activate(this, window, cx);
                        };
                    let item = if let Some(icon) = icon {
                        self.render_context_menu_item_with_icon_behavior(
                            &label,
                            icon,
                            false,
                            MenuItemBehavior::Workspace(index),
                            cx,
                            handler,
                        )
                    } else if terminal_action {
                        self.render_context_menu_item_with_behavior(
                            &label,
                            false,
                            MenuItemBehavior::Workspace(index),
                            cx,
                            handler,
                        )
                    } else {
                        self.render_context_menu_choice_item(&label, checked, index, cx, handler)
                    };
                    items.push(if let Some(target) = pane_target {
                        self.render_context_menu_pane_item(&label, target, item, cx)
                    } else {
                        item
                    });
                }
                (
                    items,
                    self.scaled(
                        if matches!(
                            menu.kind,
                            ContextMenuKind::TerminalTabCreate | ContextMenuKind::Terminal { .. }
                        ) {
                            self.styles
                                .context_menu
                                .menu_sidebar_width_px
                                .max(self.styles.context_menu.menu_tab_width_px)
                        } else {
                            self.styles.context_menu.menu_sidebar_width_px
                        },
                    ),
                )
            }
            ContextMenuKind::FileTreeResource {
                resource,
                is_dir,
                is_root,
                generation,
            } => (
                self.render_file_tree_resource_context_menu(
                    resource.clone(),
                    *is_dir,
                    *is_root,
                    *generation,
                    cx,
                ),
                self.scaled(self.styles.context_menu.menu_sidebar_width_px),
            ),
            ContextMenuKind::SidebarStarred { path } => (
                self.render_resource_menu_rows(self.starred_sidebar_menu_rows(path), cx),
                self.scaled(self.styles.context_menu.menu_sidebar_width_px),
            ),
            ContextMenuKind::Format => (
                self.render_format_context_menu(cx),
                self.scaled(if self.current_image_menu_target().is_some() {
                    188.0
                } else {
                    self.styles.context_menu.menu_format_width_px
                }),
            ),
            ContextMenuKind::FrontMatterType {
                line,
                pane_id,
                tab_id,
                source,
            } => {
                let context_matches = front_matter_type_menu_matches(
                    self.current_pane_id(),
                    self.active_tab_id.as_deref(),
                    self.buffer.text(),
                    *pane_id,
                    tab_id.as_deref(),
                    source.as_ref(),
                );
                let current = if context_matches {
                    front_matter::property_type(&self.buffer, &self.decorations, *line)
                } else {
                    None
                };
                let read_only = self.active_tab_is_read_only();
                let label = |key| crate::i18n::front_matter_type_label(self.ui_language, key);

                let ms = &self.styles.context_menu;
                let icon_styles = &self.styles.context_menu;
                let text_width = front_matter::TYPES
                    .iter()
                    .map(|ty| {
                        shortcut::estimate_text_width(
                            label(front_matter_type_label_key(*ty)),
                            self.scaled(ms.menu_item_font_size_px),
                        )
                    })
                    .fold(0.0, f32::max);
                let (icon_col_w, gap) = menu_icon_column_metrics(
                    ms.menu_format_icon_size_px,
                    icon_styles.menu_item_check_size_px,
                    icon_styles.menu_item_action_gap_px,
                );
                let width = (text_width
                    + self.scaled(
                        2.0 * ms.menu_border_width_px
                            + 2.0 * ms.menu_item_padding_x_px
                            + icon_col_w
                            + 2.0 * gap
                            + icon_styles.menu_item_check_size_px,
                    ))
                .ceil();
                let mut items = Vec::with_capacity(front_matter::TYPES.len());
                for (index, target) in front_matter::TYPES.into_iter().enumerate() {
                    let enabled = self.front_matter_menu_choice_enabled(&menu.kind, target);
                    let disabled_reason = if enabled {
                        None
                    } else if !context_matches || current.is_none() {
                        Some(label("changed"))
                    } else if read_only {
                        Some(label("read_only"))
                    } else {
                        Some(label("changed"))
                    };
                    let kind = menu.kind.clone();
                    items.push(self.render_front_matter_type_choice_item(
                        (index, target),
                        current == Some(target),
                        disabled_reason,
                        cx,
                        move |this, cx| {
                            this.activate_front_matter_menu_choice(&kind, target, cx);
                        },
                    ));
                }
                (items, width)
            }
            ContextMenuKind::Pdf { image, .. } => {
                let [first_enabled, second_enabled] = self.pdf_menu_enabled(&menu.kind, cx);
                let entries = if image.is_some() {
                    [
                        (
                            format!("{}...", self.t(crate::i18n::TextKey::SaveAs)),
                            "pdf-menu-save-image",
                            first_enabled,
                        ),
                        (
                            self.t(crate::i18n::TextKey::CopyToClipboard).to_string(),
                            "pdf-menu-copy-image",
                            second_enabled,
                        ),
                    ]
                } else {
                    [
                        (
                            self.t(crate::i18n::TextKey::Copy).to_string(),
                            "pdf-menu-copy",
                            first_enabled,
                        ),
                        (
                            self.t(crate::i18n::TextKey::SelectAll).to_string(),
                            "pdf-menu-select-all",
                            second_enabled,
                        ),
                    ]
                };
                let mut items = Vec::new();
                for (index, (label, id, enabled)) in entries.into_iter().enumerate() {
                    let kind = menu.kind.clone();
                    items.push(
                        crate::ui::list::list_item(
                            self.styles.menu_item(false),
                            crate::style::ControlState {
                                disabled: !enabled,
                                selected: self.workspace_menu_selected == Some(index),
                                ..Default::default()
                            },
                            self.ui_scale,
                        )
                        .id(id)
                        .debug_selector(move || id.to_string())
                        .on_hover(cx.listener(move |editor, hovered, _, cx| {
                            if enabled && *hovered && editor.workspace_menu_selected != Some(index)
                            {
                                editor.workspace_menu_selected = Some(index);
                                cx.notify();
                            }
                        }))
                        .child(label)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |editor, _, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                if !enabled {
                                    return;
                                }
                                editor.suppress_editor_mouse_up_for_current_menu_event(cx);
                                editor.activate_pdf_menu_item(&kind, index, cx);
                            }),
                        )
                        .into_any_element(),
                    );
                }
                (
                    items,
                    self.scaled(self.styles.context_menu.menu_sidebar_width_px),
                )
            }
            ContextMenuKind::FormatMore => (
                if self.inline_format_toolbar_owns_menu() {
                    self.render_inline_format_more_menu(cx)
                } else {
                    self.render_format_more_context_menu(true, cx)
                },
                self.scaled(self.styles.context_menu.menu_format_width_px),
            ),
            ContextMenuKind::Export { .. } => (
                Vec::new(),
                self.scaled(self.styles.context_menu.menu_format_width_px),
            ),
            ContextMenuKind::FormatHeading => (
                if self.inline_format_toolbar_owns_menu() {
                    self.render_inline_turn_into_menu(cx)
                } else {
                    self.render_heading_context_menu(cx)
                },
                self.scaled(self.styles.context_menu.menu_format_width_px),
            ),
            ContextMenuKind::WikiLink => (
                self.render_wiki_link_context_menu(cx),
                self.scaled(self.styles.context_menu.menu_sidebar_width_px),
            ),
            ContextMenuKind::Tab { tab_id } => (
                self.render_tab_context_menu(tab_id, cx),
                self.scaled(self.styles.context_menu.menu_tab_width_px),
            ),
            ContextMenuKind::TableBorder {
                table_start_line,
                is_column,
                index,
            } => (
                self.render_table_context_submenu(
                    *table_start_line,
                    if *is_column { 0 } else { *index },
                    if *is_column { *index } else { 0 },
                    Some(*is_column),
                    cx,
                ),
                self.scaled(TABLE_CONTEXT_MENU_WIDTH_PX),
            ),
            ContextMenuKind::Table {
                table_start_line,
                row,
                col,
            } => (
                self.render_table_context_submenu(*table_start_line, *row, *col, None, cx),
                self.scaled(TABLE_CONTEXT_MENU_WIDTH_PX),
            ),
            ContextMenuKind::TableResize { table_start_line } => (
                self.render_table_size_picker(*table_start_line, cx),
                self.scaled(105.0),
            ),
        };

        let estimated_menu_height =
            if matches!(menu.kind, ContextMenuKind::Format) && self.slash_menu_start.is_some() {
                // Choose the side using the unfiltered height. Otherwise narrowing
                // the query can flip the menu across the anchor row mid-typing.
                self.estimated_context_menu_height(self.slash_menu_items().len())
            } else if matches!(menu.kind, ContextMenuKind::TableResize { .. }) {
                self.scaled(105.0 + self.styles.context_menu.menu_item_height_px)
            } else if matches!(
                menu.kind,
                ContextMenuKind::Table { .. } | ContextMenuKind::TableBorder { .. }
            ) {
                self.format_submenu_height(&menu.kind)
            } else {
                self.estimated_context_menu_height(items.len())
            };
        let anchor_height = self.context_menu_anchor_height(&menu.kind);
        let side_menu_toolbar_bounds = self
            .format_toolbar_owns_hover_menu()
            .then(|| {
                self.line_format_toolbar_line
                    .and_then(|_| self.line_format_toolbar_bounds)
            })
            .flatten();
        let toolbar_bounds = side_menu_toolbar_bounds.or_else(|| {
            self.inline_format_toolbar_owns_menu()
                .then_some(self.inline_format_toolbar_bounds)
                .flatten()
        });
        // Recompute from the live layout: filtering changes the row count and
        // the cached position can predate the frame that laid out this line.
        let anchor_position = self
            .slash_menu_position()
            .filter(|_| matches!(menu.kind, ContextMenuKind::Format))
            .unwrap_or(menu.position);
        let mut layout = if let Some(bounds) = side_menu_toolbar_bounds.filter(|_| {
            matches!(
                menu.kind,
                ContextMenuKind::FormatHeading
                    | ContextMenuKind::FormatMore
                    | ContextMenuKind::Table { .. }
                    | ContextMenuKind::TableResize { .. }
            )
        }) {
            let border_w = self.styles.window.window_border_width_px;
            let overlay_width = self.last_window_width - 2.0 * border_w;
            let overlay_height = self.last_window_height - 2.0 * border_w;
            let margin = self
                .scaled(self.styles.context_menu.menu_max_height_margin_px)
                .max(4.0);
            let gap = self.scaled(self.styles.context_menu.menu_submenu_gap_px);
            let (toolbar_left, toolbar_top) = self.context_menu_overlay_coordinates(bounds.origin);
            let (left, top) = toolbar_side_menu_position(
                toolbar_left,
                toolbar_top,
                f32::from(bounds.size.width),
                f32::from(bounds.size.height),
                width,
                estimated_menu_height,
                overlay_width,
                overlay_height,
                gap,
                margin,
                matches!(
                    menu.kind,
                    ContextMenuKind::FormatMore | ContextMenuKind::Table { .. }
                ),
            );
            let align_bottom = matches!(
                menu.kind,
                ContextMenuKind::FormatMore | ContextMenuKind::Table { .. }
            );
            ContextMenuPanelLayout {
                left,
                estimated_top: if align_bottom { 0.0 } else { top },
                max_height: (overlay_height - 2.0 * margin).max(self.scaled(100.0)),
                bottom_anchor: align_bottom.then(|| {
                    (overlay_height - (toolbar_top + f32::from(bounds.size.height))).max(0.0)
                }),
                overlay_width,
                overlay_height,
                margin,
            }
        } else if let Some(bounds) = self
            .inline_format_toolbar_owns_menu()
            .then_some(self.inline_format_toolbar_bounds)
            .flatten()
        {
            let border_w = self.styles.window.window_border_width_px;
            let overlay_width = self.last_window_width - 2.0 * border_w;
            let overlay_height = self.last_window_height - 2.0 * border_w;
            let margin = self
                .scaled(self.styles.context_menu.menu_max_height_margin_px)
                .max(4.0);
            let gap = -self.scaled(2.0);
            let (toolbar_left, toolbar_top) = self.context_menu_overlay_coordinates(bounds.origin);
            inline_toolbar_submenu_layout(
                toolbar_left,
                toolbar_top,
                f32::from(bounds.size.width),
                f32::from(bounds.size.height),
                width,
                estimated_menu_height,
                overlay_width,
                overlay_height,
                gap,
                margin,
                matches!(menu.kind, ContextMenuKind::FormatMore),
                self.scaled(100.0),
            )
        } else {
            self.context_menu_panel_layout_with_anchor(
                anchor_position,
                width,
                estimated_menu_height,
                anchor_height,
            )
        };
        if matches!(menu.kind, ContextMenuKind::SidebarSettings) {
            let margin = self.scaled(8.0);
            layout.left = margin.min((layout.overlay_width - width).max(0.0));
            let status_bar = self.styles.status_bar();
            let footer_height = self.scaled(status_bar.height_px)
                - if status_bar.show_top_border {
                    self.styles.workspace_roots_separator().thickness_px
                } else {
                    0.0
                };
            let bottom_anchor = (footer_height + margin).min(layout.overlay_height);
            layout.bottom_anchor = Some(bottom_anchor);
            layout.max_height = (layout.overlay_height - bottom_anchor - margin).max(1.0);
        }
        if matches!(menu.kind, ContextMenuKind::TableResize { .. }) && toolbar_bounds.is_none() {
            let (anchor_x, anchor_y) = self.context_menu_overlay_coordinates(anchor_position);
            layout.left = anchor_x;
            layout.estimated_top = anchor_y;
            layout.bottom_anchor = None;
            layout.max_height = (layout.overlay_height - anchor_y).max(1.0);
        }
        let export_submenu_open =
            matches!(self.context_submenu, Some(ContextMenuKind::Export { .. }));
        let main_menu = self.render_context_menu_panel("context-menu", layout, width, items, cx);
        let format_submenu_open = matches!(
            menu.kind,
            ContextMenuKind::Format | ContextMenuKind::Table { .. }
        ) && self.context_submenu.is_some()
            && !self.format_toolbar_owns_hover_menu()
            && self.can_render_format_submenu();
        let submenu = if export_submenu_open || format_submenu_open {
            self.generic_menu.rendering_submenu.set(true);
            let submenu_kind = self.context_submenu.as_ref().cloned();
            let submenu_items = match submenu_kind.as_ref() {
                Some(ContextMenuKind::Export { source }) => {
                    self.render_export_context_submenu(source, cx)
                }
                Some(ContextMenuKind::FormatHeading) => self.render_heading_context_menu(cx),
                Some(ContextMenuKind::FormatMore) => {
                    self.render_format_more_context_menu(false, cx)
                }
                Some(ContextMenuKind::Table {
                    table_start_line,
                    row,
                    col,
                }) => self.render_table_context_submenu(*table_start_line, *row, *col, None, cx),
                _ => Vec::new(),
            };
            self.generic_menu.rendering_submenu.set(false);
            let submenu_width = if export_submenu_open {
                self.scaled(self.styles.context_menu.menu_export_width_px)
            } else if matches!(submenu_kind, Some(ContextMenuKind::Table { .. })) {
                self.scaled(TABLE_CONTEXT_MENU_WIDTH_PX)
            } else {
                self.scaled(self.styles.context_menu.menu_format_width_px)
            };
            let submenu_layout = match submenu_kind.as_ref() {
                Some(kind @ ContextMenuKind::Export { .. }) => self.export_submenu_layout(
                    layout,
                    width,
                    submenu_width,
                    self.format_submenu_height(kind),
                ),
                Some(kind) => {
                    self.format_submenu_layout(menu, kind)
                        .unwrap_or(ContextMenuPanelLayout {
                            left: layout.left + width,
                            estimated_top: layout.estimated_top,
                            max_height: layout.max_height,
                            bottom_anchor: None,
                            overlay_width: layout.overlay_width,
                            overlay_height: layout.overlay_height,
                            margin: layout.margin,
                        })
                }
                None => layout,
            };
            Some(self.render_context_menu_panel(
                "context-submenu",
                submenu_layout,
                submenu_width,
                submenu_items,
                cx,
            ))
        } else {
            None
        };

        let active_table = match menu.kind {
            ContextMenuKind::Table {
                table_start_line, ..
            } => Some(table_start_line),
            _ => match self.context_submenu {
                Some(ContextMenuKind::Table {
                    table_start_line, ..
                }) => Some(table_start_line),
                _ => None,
            },
        };
        let cells_popup = self
            .table_adjustment_menu
            .popup_table
            .filter(|table| Some(*table) == active_table)
            .zip(self.table_adjustment_menu.bounds.get())
            .map(|(table_start_line, bounds)| {
                let (left, top) = self.context_menu_overlay_coordinates(bounds.origin);
                let popup_width = self.scaled(105.0);
                let gap = self.scaled(self.styles.context_menu.menu_submenu_gap_px);
                let popup_layout = table_cells_popup_layout(
                    Bounds::new(Point::new(px(left), px(top)), bounds.size),
                    layout,
                    popup_width,
                    gap,
                );
                let picker = self.render_table_size_picker(table_start_line, cx);
                self.render_context_menu_panel(
                    "table-cells-popup",
                    popup_layout,
                    popup_width,
                    picker,
                    cx,
                )
            });

        let mut backdrop = Vec::new();
        if let Some(bounds) = toolbar_bounds {
            let (left, top) = self.context_menu_overlay_coordinates(bounds.origin);
            let right = left + f32::from(bounds.size.width);
            let bottom = top + f32::from(bounds.size.height);
            for (x, y, width, height) in [
                (0.0, 0.0, layout.overlay_width, top),
                (
                    0.0,
                    bottom,
                    layout.overlay_width,
                    layout.overlay_height - bottom,
                ),
                (0.0, top, left, bottom - top),
                (right, top, layout.overlay_width - right, bottom - top),
            ] {
                backdrop.push(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .w(px(width.max(0.0)))
                        .h(px(height.max(0.0)))
                        .occlude()
                        .on_scroll_wheel(cx.listener(
                            |this, event: &gpui::ScrollWheelEvent, window, cx| {
                                let over_editor = this
                                    .line_format_toolbar_line
                                    .and_then(|line| {
                                        this.line_format_toolbar_geometries
                                            .iter()
                                            .find(|geometry| geometry.line == line)
                                    })
                                    .is_some_and(|geometry| {
                                        geometry.viewport.contains(&event.position)
                                    });
                                if over_editor {
                                    this.on_scroll(event, window, cx);
                                }
                                cx.stop_propagation();
                            },
                        ))
                        .into_any_element(),
                );
            }
        }

        div()
            .id("context-menu-anchor")
            .when(self.context_menu_takes_focus(), |this| {
                this.track_focus(self.context_menu_focus.handle(0))
            })
            .absolute()
            .left(px(0.0))
            .top(px(0.0))
            .w_full()
            .h_full()
            .when(toolbar_bounds.is_none(), |this| this.occlude())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    if toolbar_bounds
                        .is_some_and(|bounds| bounds.contains(&window.mouse_position()))
                    {
                        return;
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                    this.close_context_menu(cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|_, _, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|_, _, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|_, _, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                }),
            )
            .children(backdrop)
            .child(main_menu)
            .when_some(submenu, |this, submenu| this.child(submenu))
            .when_some(cells_popup, |this, popup| this.child(popup))
            .into_any_element()
    }
}

fn slash_menu_position_for_layout(
    layout_dirty: bool,
    last_measured: Option<SlashMenuAnchor>,
    scroll_offset: f32,
    current_measurement: impl FnOnce() -> Point<Pixels>,
) -> Point<Pixels> {
    if layout_dirty {
        if let Some(anchor) = last_measured {
            return anchor.at_scroll_offset(scroll_offset);
        }
    }
    current_measurement()
}

fn slash_menu_item_matches(item: &SlashMenuItem, lowercase_filter: &str) -> bool {
    lowercase_filter.is_empty()
        || item.label.to_lowercase().contains(lowercase_filter)
        || item.filter_text.contains(lowercase_filter)
}

fn context_menu_panel_layout_geometry(
    x: f32,
    y: f32,
    width: f32,
    estimated_menu_height: f32,
    anchor_height: f32,
    overlay_w: f32,
    overlay_h: f32,
    margin: f32,
    min_height: f32,
) -> ContextMenuPanelLayout {
    let pos_x = x.clamp(0.0, overlay_w);
    let pos_y = y.clamp(0.0, overlay_h);
    // Input-anchored positions are the bottom of the visual row.
    let anchor_top_y = (pos_y - anchor_height).max(0.0);
    let space_right = overlay_w - pos_x - margin;
    let space_left = pos_x - margin;
    let space_below = overlay_h - pos_y - margin;
    let space_above = anchor_top_y - margin;
    let open_right = space_right >= width || space_right >= space_left;
    let open_down = space_below >= estimated_menu_height || space_below >= space_above;
    let left = if open_right {
        pos_x
    } else {
        (pos_x - width).max(margin)
    };
    let available_height = if open_down { space_below } else { space_above };
    // Input menus should never cover the anchor row, even in a short window.
    let max_height = available_height.max(if anchor_height > 0.0 { 1.0 } else { min_height });
    ContextMenuPanelLayout {
        left,
        estimated_top: if open_down {
            pos_y
        } else {
            (anchor_top_y - estimated_menu_height).max(margin)
        },
        max_height,
        bottom_anchor: if open_down {
            None
        } else {
            Some(overlay_h - anchor_top_y)
        },
        overlay_width: overlay_w,
        overlay_height: overlay_h,
        margin,
    }
}

fn line_format_action(block_type: &BlockType) -> FormatMenuAction {
    match block_type {
        BlockType::Heading(1) => FormatMenuAction::Heading1,
        BlockType::Heading(2) => FormatMenuAction::Heading2,
        BlockType::Heading(3) => FormatMenuAction::Heading3,
        BlockType::Heading(4) => FormatMenuAction::Heading4,
        BlockType::Heading(5) => FormatMenuAction::Heading5,
        BlockType::Heading(6) => FormatMenuAction::Heading6,
        BlockType::Blockquote => FormatMenuAction::Quote,
        BlockType::UnorderedList => FormatMenuAction::UnorderedList,
        BlockType::OrderedList => FormatMenuAction::OrderedList,
        BlockType::TaskList(_) => FormatMenuAction::Todo,
        BlockType::CodeBlock | BlockType::CodeBlockFence => FormatMenuAction::CodeBlock,
        BlockType::HorizontalRule => FormatMenuAction::HorizontalRule,
        BlockType::Table => FormatMenuAction::Table,
        BlockType::Normal | BlockType::Heading(_) => FormatMenuAction::Paragraph,
    }
}

#[cfg(test)]
mod format_toolbar_keyboard_tests {
    #[cfg(feature = "gpui-test-support")]
    use super::*;
    #[cfg(feature = "gpui-test-support")]
    use gpui::{Entity, Render};

    #[cfg(feature = "gpui-test-support")]
    struct Host {
        editor: Entity<EditorView>,
        interactive: bool,
    }

    #[cfg(feature = "gpui-test-support")]
    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let toolbar = self.editor.update(cx, |editor, cx| {
                editor.render_format_toolbar(500.0, 1.0, self.interactive, false, Some(0), cx)
            });
            div().tab_group().child(toolbar)
        }
    }

    #[cfg(feature = "gpui-test-support")]
    #[gpui::test]
    fn toolbar_buttons_accept_keyboard_activation(cx: &mut gpui::TestAppContext) {
        let (host, cx) = cx.add_window_view(|_, cx| Host {
            editor: cx.new(|cx| EditorView::new_with_mode(cx, true, false, Some("text"), false)),
            interactive: true,
        });
        cx.run_until_parked();
        cx.update(|window, _| window.focus_next());
        cx.run_until_parked();
        cx.simulate_keystrokes("space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let editor = host.read(cx).editor.read(cx);
            assert_eq!(editor.buffer.text(), "# text");
        });
    }

    #[cfg(feature = "gpui-test-support")]
    struct InlineHost {
        editor: Entity<EditorView>,
        interactive: bool,
    }

    #[cfg(feature = "gpui-test-support")]
    impl Render for InlineHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let toolbar = self.editor.update(cx, |editor, cx| {
                editor.render_inline_format_toolbar(500.0, self.interactive, cx)
            });
            div().tab_group().child(toolbar)
        }
    }

    #[cfg(feature = "gpui-test-support")]
    #[gpui::test]
    fn inline_toolbar_pointer_activation_preserves_selection(cx: &mut gpui::TestAppContext) {
        let (host, cx) = cx.add_window_view(|_, cx| InlineHost {
            editor: cx.new(|cx| EditorView::new_with_mode(cx, true, false, Some("text"), false)),
            interactive: true,
        });
        cx.update(|_, cx| {
            let editor = host.read(cx).editor.clone();
            editor.update(cx, |editor, _| {
                editor.set_selection_range(0..4);
            });
        });
        cx.run_until_parked();
        let position = cx.debug_bounds(FMT_BOLD_SVG).unwrap().center();
        cx.simulate_click(position, Default::default());
        cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(host.read(cx).editor.read(cx).buffer.text(), "**text**"));
    }

    #[cfg(feature = "gpui-test-support")]
    #[gpui::test]
    fn toolbar_pointer_activation_preserves_selection(cx: &mut gpui::TestAppContext) {
        let (host, cx) = cx.add_window_view(|_, cx| Host {
            editor: cx.new(|cx| EditorView::new_with_mode(cx, true, false, Some("text"), false)),
            interactive: true,
        });
        cx.update(|_, cx| {
            let editor = host.read(cx).editor.clone();
            editor.update(cx, |editor, _| {
                editor.set_selection_range(0..4);
            });
        });
        cx.run_until_parked();
        let position = cx.debug_bounds(HEADING_1_SVG_PATH).unwrap().center();
        cx.simulate_click(position, Default::default());
        cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(host.read(cx).editor.read(cx).buffer.text(), "# text"));
    }

    #[cfg(feature = "gpui-test-support")]
    #[gpui::test]
    fn toolbar_more_button_opens_keyboard_menu(cx: &mut gpui::TestAppContext) {
        let (host, cx) = cx.add_window_view(|_, cx| Host {
            editor: cx.new(|cx| {
                let mut editor = EditorView::new_with_mode(cx, true, false, Some("text"), false);
                editor.line_format_toolbar_line = Some(0);
                editor.styles.ui.spec.animations_enabled = false;
                editor
            }),
            interactive: true,
        });
        cx.run_until_parked();
        cx.update(|window, _| window.focus_next());
        cx.run_until_parked();
        for _ in 0..13 {
            cx.simulate_keystrokes("tab");
            cx.run_until_parked();
        }
        cx.simulate_keystrokes("space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let editor = host.read(cx).editor.read(cx);
            assert!(matches!(
                editor.context_menu.as_ref().map(|menu| &menu.kind),
                Some(ContextMenuKind::FormatMore)
            ));
            assert!(editor.format_toolbar_menu_origin.is_some());
        });
    }

    #[cfg(feature = "gpui-test-support")]
    #[gpui::test]
    fn inactive_toolbar_buttons_cannot_be_activated(cx: &mut gpui::TestAppContext) {
        let (host, cx) = cx.add_window_view(|_, cx| Host {
            editor: cx.new(|cx| EditorView::new_with_mode(cx, true, false, Some("text"), false)),
            interactive: false,
        });
        cx.run_until_parked();
        cx.update(|window, _| window.focus_next());
        cx.simulate_keystrokes("space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        let position = cx.debug_bounds(HEADING_1_SVG_PATH).unwrap().center();
        cx.simulate_click(position, Default::default());
        cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(host.read(cx).editor.read(cx).buffer.text(), "text"));
    }

    #[cfg(feature = "gpui-test-support")]
    #[gpui::test]
    fn line_toolbar_block_actions_duplicate_and_delete(cx: &mut gpui::TestAppContext) {
        let (editor, cx) = cx.add_window_view(|_, cx| {
            let mut editor =
                EditorView::new_with_mode(cx, true, false, Some("alpha\nbeta\ngamma"), false);
            editor.embedded_editor = false;
            editor.styles.ui.spec.animations_enabled = false;
            editor
        });
        cx.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor.duplicate_line_at(1, cx);
                assert_eq!(editor.buffer.text(), "alpha\nbeta\nbeta\ngamma");
                editor.delete_line_at(1, cx);
                assert_eq!(editor.buffer.text(), "alpha\nbeta\ngamma");
                editor.delete_line_at(2, cx);
                assert_eq!(editor.buffer.text(), "alpha\nbeta");
            });
        });
    }

    #[cfg(feature = "gpui-test-support")]
    #[gpui::test]
    fn active_inline_format_actions_detect_multiple_spans(cx: &mut gpui::TestAppContext) {
        let (editor, cx) = cx.add_window_view(|_, cx| {
            EditorView::new_with_mode(cx, true, false, Some("***both*** and ==hi=="), false)
        });
        cx.update(|_, cx| {
            editor.update(cx, |editor, _| {
                editor.reparse();
                editor.set_selection_range(3..7);
                let active = editor.active_inline_format_actions();
                assert!(active.contains(&FormatMenuAction::Bold));
                assert!(active.contains(&FormatMenuAction::Italic));
                assert!(!active.contains(&FormatMenuAction::Highlight));

                editor.set_selection_range(17..19);
                let active = editor.active_inline_format_actions();
                assert!(active.contains(&FormatMenuAction::Highlight));
                assert!(!active.contains(&FormatMenuAction::Bold));
            });
        });
    }

    #[cfg(feature = "gpui-test-support")]
    #[gpui::test]
    fn toolbar_table_adjustment_accepts_keyboard_activation(cx: &mut gpui::TestAppContext) {
        let (host, cx) = cx.add_window_view(|_, cx| Host {
            editor: cx.new(|cx| {
                let mut editor = EditorView::new_with_mode(
                    cx,
                    true,
                    false,
                    Some("| A |\n| --- |\n| value |\n"),
                    false,
                );
                editor.line_format_toolbar_line = Some(0);
                editor.styles.ui.spec.animations_enabled = false;
                editor
            }),
            interactive: true,
        });
        cx.run_until_parked();
        cx.update(|window, _| window.focus_prev());
        cx.run_until_parked();
        cx.simulate_keystrokes("shift-tab");
        cx.run_until_parked();
        cx.simulate_keystrokes("space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert!(matches!(
                host.read(cx)
                    .editor
                    .read(cx)
                    .context_menu
                    .as_ref()
                    .map(|menu| &menu.kind),
                Some(ContextMenuKind::TableResize {
                    table_start_line: 0
                }),
            ));
        });
    }

    #[cfg(feature = "gpui-test-support")]
    #[gpui::test]
    fn inline_toolbar_stays_visible_while_submenu_is_open(cx: &mut gpui::TestAppContext) {
        let (editor, cx) = cx.add_window_view(|_, cx| {
            let mut editor = EditorView::new_with_mode(cx, true, false, Some("hello world"), false);
            editor.embedded_editor = false;
            editor.styles.ui.spec.animations_enabled = false;
            editor
        });
        cx.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor.reparse();
                editor.set_selection_range(0..5);
                let pane_id = editor.focused_pane_id;
                assert!(editor.should_show_inline_format_toolbar(pane_id));

                for kind in [ContextMenuKind::FormatHeading, ContextMenuKind::FormatMore] {
                    editor.toggle_inline_toolbar_menu(kind.clone(), None, cx);
                    editor.inline_format_toolbar_bounds = None;
                    assert!(editor.inline_format_toolbar_menu_open);
                    assert!(editor.inline_format_toolbar_owns_menu());
                    assert!(editor.should_show_inline_format_toolbar(pane_id));

                    editor.close_context_menu_immediately(cx);
                    assert!(!editor.inline_format_toolbar_menu_open);
                    assert!(!editor.inline_format_toolbar_owns_menu());
                    assert!(editor.should_show_inline_format_toolbar(pane_id));
                }
            });
        });
    }
}

#[cfg(test)]
mod front_matter_type_menu_tests {
    use super::{
        front_matter, front_matter_type_choice_enabled, front_matter_type_label_key,
        front_matter_type_menu_matches,
    };
    use front_matter::FrontMatterType as Type;

    #[test]
    fn type_menu_requires_the_same_pane_tab_and_entire_source() {
        let source = "---\nvalue: hello\n---\nbody\n";
        assert!(front_matter_type_menu_matches(
            1,
            Some("tab"),
            source,
            1,
            Some("tab"),
            source,
        ));
        assert!(front_matter_type_menu_matches(
            1, None, source, 1, None, source
        ));
        assert!(!front_matter_type_menu_matches(
            2,
            Some("tab"),
            source,
            1,
            Some("tab"),
            source,
        ));
        assert!(!front_matter_type_menu_matches(
            1,
            Some("other"),
            source,
            1,
            Some("tab"),
            source,
        ));
        assert!(!front_matter_type_menu_matches(
            1,
            None,
            source,
            1,
            Some("tab"),
            source,
        ));
        assert!(!front_matter_type_menu_matches(
            1,
            Some("tab"),
            "---\nvalue: hello\n---\nchanged body\n",
            1,
            Some("tab"),
            source,
        ));
    }

    #[test]
    fn stale_context_disables_all_choices_without_planning() {
        let source = "---\nvalue: !custom hello\n---\nbody\n";
        let buffer = crate::buffer::Buffer::from_text(source);
        let decorations = crate::markdown::parse_decorations(source);
        for (pane, tab, current_source) in [
            (2, Some("tab"), source),
            (1, Some("other"), source),
            (1, None, source),
            (
                1,
                Some("tab"),
                "---\nvalue: !custom hello\n---\nchanged body\n",
            ),
            (1, Some("tab"), "---\nvalue: changed\n---\nbody\n"),
        ] {
            let context_matches =
                front_matter_type_menu_matches(pane, tab, current_source, 1, Some("tab"), source);
            let current = if context_matches {
                front_matter::property_type(&buffer, &decorations, 1)
            } else {
                None
            };
            assert!(!context_matches);
            for target in front_matter::TYPES {
                assert!(!front_matter_type_choice_enabled(
                    current,
                    target,
                    false,
                    || panic!("stale contexts must not plan edits"),
                ));
            }
        }
    }

    #[test]
    fn unavailable_and_current_choices_skip_conversion_planning() {
        let must_not_plan = || panic!("conversion planning should be skipped");
        for target in front_matter::TYPES {
            assert!(!front_matter_type_choice_enabled(
                None,
                target,
                false,
                must_not_plan,
            ));
            assert!(front_matter_type_choice_enabled(
                Some(target),
                target,
                false,
                must_not_plan,
            ));
            for current in front_matter::TYPES.into_iter().chain([Type::Raw]) {
                assert!(!front_matter_type_choice_enabled(
                    Some(current),
                    target,
                    true,
                    must_not_plan,
                ));
            }
        }
        assert!(!front_matter_type_choice_enabled(
            Some(Type::Text),
            Type::Raw,
            false,
            must_not_plan,
        ));
    }

    #[test]
    fn every_source_type_can_choose_every_selectable_type() {
        for current in front_matter::TYPES.into_iter().chain([Type::Raw]) {
            for target in front_matter::TYPES {
                assert!(front_matter_type_choice_enabled(
                    Some(current),
                    target,
                    false,
                    || true,
                ));
            }
        }
    }

    #[test]
    fn choices_still_require_a_lexically_valid_edit_plan() {
        for current in front_matter::TYPES.into_iter().chain([Type::Raw]) {
            for target in front_matter::TYPES {
                assert_eq!(
                    front_matter_type_choice_enabled(Some(current), target, false, || false),
                    current == target,
                );
            }
        }
    }

    #[test]
    fn lossy_raw_and_collection_choices_follow_the_reset_capable_plan() {
        for source in [
            "---\nvalue: hello\n---\n",
            "---\nvalue: |-\n  hello\n  world\n---\n",
            "---\nvalue: true\n---\n",
            "---\nvalue: 2026-10-13\n---\n",
            "---\nvalue: 2026-10-13T12:30:00\n---\n",
            "---\nvalue: [hello, world]\n---\n",
            "---\nvalue: 42\n---\n",
            "---\nvalue: null\n---\n",
            "---\nvalue: {nested: value}\n---\n",
            "---\nvalue: !custom hello\n---\n",
            "---\nvalue: &anchor hello\n---\n",
            "---\nvalue: *anchor\n---\n",
            "---\nvalue:\n  nested: value\n  # child comment\n---\n",
        ] {
            let buffer = crate::buffer::Buffer::from_text(source);
            let decorations = crate::markdown::parse_decorations(source);
            let current = front_matter::property_type(&buffer, &decorations, 1);
            assert!(current.is_some(), "{source}");
            for target in front_matter::TYPES {
                assert!(
                    front_matter_type_choice_enabled(current, target, false, || {
                        front_matter::type_change_edit(&buffer, &decorations, 1, target).is_some()
                    }),
                    "{current:?} -> {target:?}: {source}",
                );
                assert_eq!(buffer.text(), source);
            }
        }
    }

    #[test]
    fn non_property_contexts_disable_all_choices_without_planning() {
        let source = "---\n# comment\nvalue:\n  - child\n---\nbody\n";
        let buffer = crate::buffer::Buffer::from_text(source);
        let decorations = crate::markdown::parse_decorations(source);
        for line in [0, 1, 3, 4, 5, buffer.line_count()] {
            let current = front_matter::property_type(&buffer, &decorations, line);
            assert_eq!(current, None, "line {line}");
            for target in front_matter::TYPES {
                assert!(!front_matter_type_choice_enabled(
                    current,
                    target,
                    false,
                    || panic!("non-property contexts must not plan edits"),
                ));
                assert!(
                    front_matter::type_change_edit(&buffer, &decorations, line, target).is_none()
                );
            }
        }
    }

    #[test]
    fn exactly_nine_distinct_types_are_selectable_and_raw_is_not_one() {
        let keys: std::collections::HashSet<_> = front_matter::TYPES
            .iter()
            .copied()
            .map(front_matter_type_label_key)
            .collect();
        assert_eq!(keys.len(), 9);
        assert!(!keys.contains(front_matter_type_label_key(Type::Raw)));
        for &language in crate::i18n::UiLanguage::supported() {
            for key in &keys {
                assert!(!crate::i18n::front_matter_type_label(language, key).is_empty());
            }
        }
    }
}

#[cfg(test)]
mod slash_menu_tests {
    use super::*;

    #[test]
    fn zero_matches_keep_the_query_available_for_backspacing() {
        let item = SlashMenuItem {
            label: "Code Block".into(),
            filter_text: "code block",
            icon: None,
            shortcut: None,
            action: FormatMenuAction::CodeBlock,
        };
        let mut buffer = crate::buffer::Buffer::from_text("/codezzz");
        let query =
            input_ime::slash_menu_query(buffer.text(), 0, buffer.len(), true, false).unwrap();
        assert!(!slash_menu_item_matches(&item, &query.to_lowercase()));
        assert_eq!(buffer.text(), "/codezzz");

        buffer.replace(5..8, "");
        let query =
            input_ime::slash_menu_query(buffer.text(), 0, buffer.len(), true, false).unwrap();
        assert!(slash_menu_item_matches(&item, &query.to_lowercase()));
        assert_eq!(buffer.text(), "/code");
    }

    #[test]
    fn slash_anchor_ignores_provisional_geometry_until_prepaint_finishes() {
        let measured = SlashMenuAnchor {
            position: gpui::point(gpui::px(100.0), gpui::px(300.0)),
            row_height: 24.0,
            scroll_offset: 120.0,
        };
        let provisional = gpui::point(gpui::px(100.0), gpui::px(90.0));
        assert_eq!(
            slash_menu_position_for_layout(true, Some(measured), 120.0, || {
                panic!("must not measure invalid layout")
            }),
            measured.position
        );
        assert_eq!(
            slash_menu_position_for_layout(true, Some(measured), 140.0, || provisional),
            gpui::point(gpui::px(100.0), gpui::px(280.0))
        );
        let settled = gpui::point(gpui::px(100.0), gpui::px(280.0));
        assert_eq!(
            slash_menu_position_for_layout(true, None, 140.0, || provisional),
            provisional
        );
        assert_eq!(
            slash_menu_position_for_layout(false, Some(measured), 140.0, || settled),
            settled
        );
    }

    #[test]
    fn filtered_menu_keeps_the_same_row_edge_and_direction() {
        let layout = |y| {
            context_menu_panel_layout_geometry(
                120.0, y, 200.0, 250.0, 20.0, 800.0, 400.0, 8.0, 100.0,
            )
        };
        let above = layout(340.0);
        assert_eq!(above.bottom_anchor, Some(80.0));
        // The actual (filtered) panel shrinks toward the row, not away from it.
        for visible_height in [250.0, 80.0, 20.0] {
            let top = above.overlay_height - above.bottom_anchor.unwrap() - visible_height;
            assert_eq!(top + visible_height, 320.0);
        }
        assert_eq!(above.max_height, 312.0);
        let below = layout(100.0);
        assert_eq!(below.bottom_anchor, None);
        assert_eq!(below.estimated_top, 100.0);
        // In a constrained viewport, cap the popup rather than cover the row.
        let constrained = context_menu_panel_layout_geometry(
            120.0, 28.0, 200.0, 250.0, 20.0, 800.0, 90.0, 8.0, 100.0,
        );
        assert_eq!(constrained.estimated_top, 28.0);
        assert_eq!(constrained.max_height, 54.0);
    }
}

#[cfg(test)]
mod format_toolbar_layout_tests {
    use super::*;

    #[test]
    fn context_more_restores_actions_already_exposed_by_the_toolbar() {
        let actions = context_more_actions().map(|(action, _, _)| action);
        assert!(
            actions
                == [
                    FormatMenuAction::UnorderedList,
                    FormatMenuAction::OrderedList,
                    FormatMenuAction::Image,
                    FormatMenuAction::Table,
                    FormatMenuAction::CodeBlock,
                    FormatMenuAction::Quote,
                    FormatMenuAction::HorizontalRule,
                ]
        );
    }

    fn metrics() -> FormatToolbarMetrics {
        FormatToolbarMetrics {
            button: 22.0,
            gap: 1.0,
            padding: 8.0,
            border: 1.0,
        }
    }

    #[test]
    fn toolbar_has_the_requested_two_block_rows() {
        let ([first, second], width) = format_toolbar_layout(metrics());
        let actions = |entries: &[FormatToolbarEntry]| {
            entries
                .iter()
                .filter_map(|entry| match entry {
                    FormatToolbarEntry::Action { action, .. } => Some(*action),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert!(
            actions(&first)
                == vec![
                    FormatMenuAction::Heading1,
                    FormatMenuAction::Heading2,
                    FormatMenuAction::Heading3,
                    FormatMenuAction::Heading4,
                    FormatMenuAction::Heading5,
                    FormatMenuAction::Heading6,
                    FormatMenuAction::Paragraph
                ]
        );
        assert!(
            actions(&second)
                == vec![
                    FormatMenuAction::Todo,
                    FormatMenuAction::UnorderedList,
                    FormatMenuAction::OrderedList,
                    FormatMenuAction::Quote,
                    FormatMenuAction::CodeBlock,
                    FormatMenuAction::Table,
                ]
        );
        assert!(matches!(second.last(), Some(FormatToolbarEntry::MoreMenu)));
        assert_eq!([first.len(), second.len()], [7, 7]);
        assert_eq!(width, metrics().width(&first));
    }

    #[test]
    fn inline_toolbar_exposes_core_inline_actions() {
        let actions: Vec<_> = inline_format_toolbar_actions()
            .into_iter()
            .map(|(action, _, _)| action)
            .collect();
        assert!(
            actions
                == vec![
                    FormatMenuAction::Bold,
                    FormatMenuAction::Italic,
                    FormatMenuAction::Underline,
                    FormatMenuAction::Strikethrough,
                    FormatMenuAction::InlineCode,
                    FormatMenuAction::Highlight,
                    FormatMenuAction::Link,
                ]
        );
        let more_actions: Vec<_> = inline_format_more_sections()
            .into_iter()
            .flatten()
            .map(|(action, _, _)| action)
            .collect();
        assert!(
            more_actions
                == vec![
                    FormatMenuAction::Superscript,
                    FormatMenuAction::Subscript,
                    FormatMenuAction::Footnote,
                    FormatMenuAction::WikiLink,
                    FormatMenuAction::Image,
                    FormatMenuAction::Table,
                    FormatMenuAction::HorizontalRule,
                    FormatMenuAction::DateTime,
                ]
        );
        for action in &actions {
            assert!(!more_actions.contains(action));
        }

        let turn_into: Vec<_> = inline_turn_into_sections()
            .into_iter()
            .flatten()
            .map(|(action, _)| action)
            .collect();
        assert!(
            turn_into
                == vec![
                    FormatMenuAction::Paragraph,
                    FormatMenuAction::Heading1,
                    FormatMenuAction::Heading2,
                    FormatMenuAction::Heading3,
                    FormatMenuAction::Heading4,
                    FormatMenuAction::Heading5,
                    FormatMenuAction::Heading6,
                    FormatMenuAction::Todo,
                    FormatMenuAction::UnorderedList,
                    FormatMenuAction::OrderedList,
                    FormatMenuAction::Quote,
                    FormatMenuAction::CodeBlock,
                    FormatMenuAction::CalloutTip,
                ]
        );
    }

    #[test]
    fn line_toolbar_uses_only_the_block_level_action() {
        assert!(line_format_action(&BlockType::Heading(2)) == FormatMenuAction::Heading2);
        assert!(line_format_action(&BlockType::Normal) == FormatMenuAction::Paragraph);
        assert!(line_format_action(&BlockType::Table) == FormatMenuAction::Table);
    }
}

#[cfg(test)]
mod submenu_layout_tests {
    use super::{aligned_submenu_top, toolbar_side_menu_position};

    #[test]
    fn cell_picker_stays_top_aligned_and_switches_sides_near_window_edges() {
        let overlay = super::ContextMenuPanelLayout {
            left: 0.0,
            estimated_top: 0.0,
            max_height: 600.0,
            bottom_anchor: None,
            overlay_width: 800.0,
            overlay_height: 600.0,
            margin: 8.0,
        };
        for (left, top, expected_left, expected_height) in
            [(200.0, 120.0, 424.0, 472.0), (550.0, 510.0, 441.0, 82.0)]
        {
            let parent = gpui::Bounds::new(
                gpui::point(gpui::px(left), gpui::px(top)),
                gpui::size(gpui::px(220.0), gpui::px(200.0)),
            );
            let layout = super::table_cells_popup_layout(parent, overlay, 105.0, 4.0);
            assert_eq!(layout.left, expected_left);
            assert_eq!(layout.estimated_top, top);
            assert_eq!(layout.max_height, expected_height);
            assert!(layout.bottom_anchor.is_none());
        }
    }

    #[test]
    fn submenu_top_aligns_with_trigger_when_space_below_is_available() {
        assert_eq!(aligned_submenu_top(120.0, 144.0, 180.0, 600.0, 8.0), 120.0);
    }

    #[test]
    fn submenu_bottom_aligns_with_trigger_when_only_space_above_is_available() {
        assert_eq!(aligned_submenu_top(520.0, 544.0, 180.0, 600.0, 8.0), 364.0);
    }

    #[test]
    fn toolbar_menu_uses_available_side_and_requested_vertical_edge() {
        assert_eq!(
            toolbar_side_menu_position(
                200.0, 100.0, 120.0, 140.0, 160.0, 90.0, 800.0, 600.0, 4.0, 8.0, false,
            ),
            (324.0, 100.0)
        );
        assert_eq!(
            toolbar_side_menu_position(
                650.0, 300.0, 120.0, 140.0, 160.0, 90.0, 800.0, 600.0, 4.0, 8.0, true,
            ),
            (486.0, 350.0)
        );
    }

    #[test]
    fn inline_toolbar_submenu_aligns_outer_edges_and_flips_above() {
        let left = super::inline_toolbar_submenu_layout(
            200.0, 100.0, 260.0, 30.0, 180.0, 160.0, 800.0, 600.0, -2.0, 8.0, false, 100.0,
        );
        assert_eq!(left.left, 200.0);
        assert_eq!(left.estimated_top, 128.0);
        assert!(left.bottom_anchor.is_none());

        let right = super::inline_toolbar_submenu_layout(
            200.0, 100.0, 260.0, 30.0, 180.0, 160.0, 800.0, 600.0, -2.0, 8.0, true, 100.0,
        );
        assert_eq!(right.left + 180.0, 460.0);
        assert_eq!(right.estimated_top, 128.0);
        assert!(right.bottom_anchor.is_none());

        let flipped = super::inline_toolbar_submenu_layout(
            200.0, 500.0, 260.0, 30.0, 180.0, 160.0, 800.0, 600.0, -2.0, 8.0, true, 100.0,
        );
        assert_eq!(flipped.left + 180.0, 460.0);
        assert_eq!(flipped.bottom_anchor, Some(98.0));
    }
}

#[cfg(test)]
mod table_menu_tests {
    use super::{TableMenuLayout, TableMenuSelection};
    use crate::editor::table_handles::TableBorderSelection;

    #[test]
    fn handles_only_target_the_selected_structural_axis() {
        let columns = TableBorderSelection {
            table_start_line: 7,
            is_column: true,
            anchor: 3,
            indices: vec![1, 3],
        };
        let target = TableMenuSelection::for_border(7, true, 3, Some(&columns), false);
        assert_eq!(target.rows, [0]);
        assert_eq!(target.columns, [1, 3]);
        assert_eq!((target.first_column, target.last_column), (1, 3));
        let layout = TableMenuLayout::new(false);
        assert!(layout.rows && layout.columns && layout.alignment);

        let rows = TableBorderSelection {
            table_start_line: 7,
            is_column: false,
            anchor: 2,
            indices: vec![2, 4],
        };
        let target = TableMenuSelection::for_border(7, false, 4, Some(&rows), false);
        assert_eq!(target.rows, [2, 4]);
        assert_eq!(target.columns, [0]);
        assert_eq!((target.first_row, target.last_row), (2, 4));
        let layout = TableMenuLayout::new(false);
        assert!(layout.rows && layout.columns && layout.alignment);
    }

    #[test]
    fn front_matter_column_handle_has_the_cell_menu_structure() {
        let target = TableMenuSelection::for_border(7, true, 0, None, true);
        assert_eq!(target.rows, [0]);
        let layout = TableMenuLayout::new(target.is_front_matter);
        assert!(layout.rows && !layout.columns && !layout.alignment);
        assert_eq!(layout.counts(), (8, 4));
    }

    #[test]
    fn table_menu_height_counts_match_items_and_separators_by_context() {
        assert_eq!(TableMenuLayout::new(false).counts(), (15, 5));
        assert_eq!(TableMenuLayout::new(true).counts(), (8, 4));
    }

    #[test]
    fn cross_axis_delete_targets_only_the_clicked_row_or_column() {
        let lines = [
            "| A | B | C |",
            "| --- | --- | --- |",
            "| a | b | c |",
            "| d | e | f |",
        ]
        .map(str::to_string);
        let all_columns = TableBorderSelection {
            table_start_line: 0,
            is_column: true,
            anchor: 0,
            indices: vec![0, 1, 2],
        };
        let target = TableMenuSelection::for_border(0, true, 1, Some(&all_columns), false);
        assert_eq!(target.rows, [0]);
        let updated = crate::table_ops::delete_rows_at(&lines, &target.rows);
        let model = crate::table_ops::parse_table_block(&updated);
        assert_eq!(model.header_cells, ["a", "b", "c"]);
        assert_eq!(model.data_rows, [["d", "e", "f"]]);

        let all_rows = TableBorderSelection {
            table_start_line: 0,
            is_column: false,
            anchor: 0,
            indices: vec![0, 1, 2],
        };
        let target = TableMenuSelection::for_border(0, false, 1, Some(&all_rows), false);
        assert_eq!(target.columns, [0]);
        let updated = crate::table_ops::delete_columns_at(&lines, &target.columns);
        let model = crate::table_ops::parse_table_block(&updated);
        assert_eq!(model.header_cells, ["B", "C"]);
        assert_eq!(model.data_rows, [["b", "c"], ["e", "f"]]);
    }
}
