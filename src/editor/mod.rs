mod app_settings;
mod assets;
mod attachments;
mod auto_save;
mod caret;
mod chat_panel;
mod code_commands;
mod command_palette;
mod commands;
pub(crate) mod config_paths;
mod config_store;
mod element;
pub(crate) mod export;
mod file_list;
pub(crate) mod file_ops;
mod file_tree;
mod file_watch;
mod fold;
mod front_matter;
mod front_matter_backspace;
mod front_matter_enter;
mod front_matter_groups;
mod front_matter_layout;
mod handlers;
mod helpers;
mod history_store;
mod image_view;
mod info_panel;
mod input;
mod input_entity;
mod input_ime;
mod input_table;
mod input_wrap;
mod language_detection;
mod language_picker;
mod line_diff;
mod line_drag;
mod list_viewport;
mod menus;
mod mermaid_worker;
mod minimap;
mod motion;
mod navigation_io;
mod notifications;
mod outline;
mod pane;
mod pdf;
mod pdf_view;
mod preview_overlay;
mod profiler;
mod quick_open;
mod remote;
mod render;
mod render_pane;
mod resource_transfer;
mod scaling;
#[cfg(target_os = "macos")]
pub(crate) use scaling::apply_macos_content_corner_radius_for_window;
mod scrollbar;
mod search;
mod search_index;
mod search_menu;
mod selection_toolbar;
mod session_store;
pub(crate) mod settings_panel;
mod shortcut;
mod sidebar_files;
mod sidebar_filter;
mod sidebar_motion;
mod sidebar_nav;
mod sidebar_ops;
mod sidebar_render;
mod sidebar_state;
mod sidebar_tree;
mod sidebar_ui;
mod source_edit;
mod source_input;
mod status_bar;
mod table_cell_edit;
mod table_cell_interaction;
mod table_cell_list_edit;
mod table_cell_render;
mod table_column_widths;
mod table_handles;
mod table_source;
mod tabs;
mod temp_store;
mod text_layout;
mod theme_debugger;
mod tooltip;
mod types;
mod updater;
mod whitespace;
mod workspace;
mod workspace_search;
mod workspace_strip;
mod workspace_tree;

pub(crate) use app_settings::{AppSettings, theme_kind_to_string};
pub(crate) use assets::*;
pub(crate) use attachments::AttachmentPolicy;
pub(crate) use file_list::FileListItem;
use language_detection::classify_pasted_text_kind;
pub(crate) use outline::MarkdownOutlineIndex;
pub(crate) use pane::{
    Pane, PaneId, PaneLayout, PaneResizeDrag, PaneState, SplitAxis, SplitDirection,
};
pub(crate) use scaling::{DocumentMode, DocumentModeScrollAnchor};
pub(crate) use scrollbar::{PanelScrollbarKind, PanelScrollbarState};
pub(crate) use search_menu::{SearchMenuConfig, SearchMenuRow};
pub(crate) use shortcut::{register_keybinding_overrides, set_application_menus};
pub(crate) use status_bar::IndentSettings;
pub(crate) use types::*;
pub(crate) use updater::{APP_VERSION, PreparedUpdate, UpdateState};

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Cursor as IoCursor;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Local;
use gpui::{
    Bounds, ClipboardEntry, ClipboardItem, Context, FocusHandle, Focusable, Pixels, Point, Render,
    RenderImage, ScrollHandle, SharedString, Task, WrappedLine,
};

use crate::actions::*;
use crate::buffer::Buffer;
use crate::cursor::Cursor;
use crate::i18n::{TextKey, UiLanguage};
use crate::markdown::{self, BlockType, LineDecoration};
use crate::theme::{EditorThemeMode, Theme, ThemeColorField, ThemeKind};

const CODE_BLOCK_COPY_FEEDBACK_MS: u64 = 1000;
const PANEL_ANIMATION_FRAME_MS: u64 = 8;
/// Maximum gap between consecutive single-character edits for them to be merged
/// into one undo step (word and pause grouping).
const UNDO_GROUP_INTERVAL: Duration = Duration::from_millis(1000);

fn typing_starts_undo_group(text: &str) -> bool {
    text.chars()
        .next()
        .is_some_and(|character| character.is_whitespace() || character.is_ascii_punctuation())
}
const GENERATED_PREVIEW_RENDER_BUDGET: usize = 24;
const GENERATED_PREVIEW_CACHE_RETAIN: usize = 96;
/// Entry count alone says nothing about cost: one full-width retina diagram can
/// outweigh dozens of small ones, so cap the decoded bytes as well.
const GENERATED_PREVIEW_CACHE_BYTE_BUDGET: usize = 64 * 1024 * 1024;
/// SVGs are much cheaper than decoded rasters and avoid rerunning Mermaid's
/// layout engine when an evicted offscreen preview scrolls back into view.
const GENERATED_PREVIEW_SVG_CACHE_RETAIN: usize = 512;
const GENERATED_PREVIEW_SVG_CACHE_BYTE_BUDGET: usize = 32 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct GeneratedPreviewTabCache {
    keys: HashSet<String>,
    images: HashMap<String, Option<Arc<RenderImage>>>,
    svgs: HashMap<String, Arc<str>>,
    overlays: HashMap<String, (u16, Arc<RenderImage>)>,
    views: HashMap<String, ImageViewState>,
    code_mode_preview_key: Option<String>,
    rerender_pending: bool,
}

impl GeneratedPreviewTabCache {
    fn invalidate_render_resources(&mut self, retired: &mut Vec<Arc<RenderImage>>) {
        self.svgs.clear();
        retired.extend(self.overlays.drain().map(|(_, (_, image))| image));
    }
}
const LINE_DISPLAY_CACHE_TRIM_MIN_LINES: usize = 20_000;
const LINE_DISPLAY_CACHE_MAX_CACHED_LINES: usize = 2_000;
const LINE_DISPLAY_CACHE_VISIBLE_MARGIN_LINES: usize = 600;
const LINE_DISPLAY_CACHE_CURSOR_MARGIN_LINES: usize = 200;
const LINE_DISPLAY_CACHE_TRIM_UPDATE_INTERVAL: usize = 64;
const SPARSE_LINE_GEOMETRY_BLOCK_LINES: usize = 256;
pub(super) const WELCOME_TAB_ID: &str = "welcome-1";

fn generated_preview_intersects_range(
    preview_start: usize,
    preview_end: usize,
    visible_start: usize,
    visible_end: usize,
) -> bool {
    preview_start <= visible_end && preview_end >= visible_start
}

fn generated_preview_content_in_range(decorations: &[LineDecoration], range: Range<usize>) -> bool {
    let start = range.start.min(decorations.len());
    let end = range.end.min(decorations.len()).max(start);
    decorations[start..end].iter().any(|decoration| {
        decoration.block_preview.is_some() || !decoration.inline_math_spans.is_empty()
    })
}

fn ease_in_out_cubic(t: f32) -> f32 {
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

fn text_tab_is_dirty(saved_text: Option<&str>, current_text: &str) -> bool {
    match saved_text {
        Some(saved_text) => saved_text != current_text,
        None => !current_text.is_empty(),
    }
}

/// Finds the nesting-aware matching bracket for the ASCII bracket located at
/// `bracket_offset` (a byte offset). Brackets are ASCII so byte scanning is safe
/// even for multi-byte UTF-8 text. Returns the partner's byte offset.
fn matching_bracket_offset(text: &str, bracket_offset: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let ch = *bytes.get(bracket_offset)?;
    let (open, close, forward) = match ch {
        b'(' => (b'(', b')', true),
        b'[' => (b'[', b']', true),
        b'{' => (b'{', b'}', true),
        b')' => (b'(', b')', false),
        b']' => (b'[', b']', false),
        b'}' => (b'{', b'}', false),
        _ => return None,
    };

    let mut depth: i32 = 0;
    if forward {
        let mut i = bracket_offset;
        while i < bytes.len() {
            let b = bytes[i];
            if b == open {
                depth += 1;
            } else if b == close {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            i += 1;
        }
    } else {
        let mut i = bracket_offset as isize;
        while i >= 0 {
            let b = bytes[i as usize];
            if b == close {
                depth += 1;
            } else if b == open {
                depth -= 1;
                if depth == 0 {
                    return Some(i as usize);
                }
            }
            i -= 1;
        }
    }
    None
}

fn timestamp_file_stem() -> String {
    Local::now().format("%Y%m%d%H%M%S").to_string()
}

fn image_extension(format: gpui::ImageFormat) -> &'static str {
    match format {
        gpui::ImageFormat::Png => "png",
        gpui::ImageFormat::Jpeg => "jpg",
        gpui::ImageFormat::Webp => "webp",
        gpui::ImageFormat::Gif => "gif",
        gpui::ImageFormat::Svg => "svg",
        gpui::ImageFormat::Bmp => "bmp",
        gpui::ImageFormat::Tiff => "tiff",
    }
}

fn normalize_clipboard_image(image: &gpui::Image) -> gpui::Image {
    if image.format == gpui::ImageFormat::Png {
        return image.clone();
    }

    let Ok(decoded) = image::load_from_memory(&image.bytes) else {
        return image.clone();
    };

    let mut cursor = IoCursor::new(Vec::new());
    if decoded
        .write_to(&mut cursor, image::ImageFormat::Png)
        .is_err()
    {
        return image.clone();
    }

    gpui::Image::from_bytes(gpui::ImageFormat::Png, cursor.into_inner())
}

fn is_image_path(path: &Path) -> bool {
    crate::platform::image_decode::is_image_path(path)
}

#[cfg(test)]
fn unique_import_path(directory: &Path, stem: &str, extension: Option<&str>) -> PathBuf {
    let normalized_extension = extension
        .map(str::trim)
        .filter(|extension| !extension.is_empty())
        .map(|extension| extension.trim_start_matches('.'));
    let mut suffix = 0usize;

    loop {
        let file_name = match (suffix, normalized_extension) {
            (0, Some(extension)) => format!("{stem}.{extension}"),
            (0, None) => stem.to_string(),
            (_, Some(extension)) => format!("{stem}-{suffix}.{extension}"),
            (_, None) => format!("{stem}-{suffix}"),
        };
        let candidate = directory.join(&file_name);
        if moeka_fs::local::native::metadata(&candidate).is_err() {
            return candidate;
        }
        suffix += 1;
    }
}

fn parse_file_urls_from_text(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter_map(crate::platform::paths::path_from_file_url)
        .collect()
}

// ── Layout constants ────────────────────────────────────────────────
// NOTE: Numeric layout/style constants are now in style.rs (Styles struct).
// Only non-style constants remain here.

// ── Cursor blink constants ──────────────────────────────────────────
// NOTE: Cursor timing is now in style.rs (CursorStyles).

// ── Editor element constants ────────────────────────────────────────
// NOTE: Element layout constants are now in style.rs.

// ── UI constants ────────────────────────────────────────────────────
// NOTE: UI dimension constants are now in style.rs.

#[derive(Clone)]
pub(crate) struct ContextMenu {
    pub position: Point<Pixels>,
    pub kind: ContextMenuKind,
}

#[derive(Clone, Copy)]
pub(crate) struct SlashMenuAnchor {
    pub position: Point<Pixels>,
    pub row_height: f32,
    pub scroll_offset: f32,
}

impl SlashMenuAnchor {
    fn at_scroll_offset(self, scroll_offset: f32) -> Point<Pixels> {
        Point::new(
            self.position.x,
            gpui::px(f32::from(self.position.y) + self.scroll_offset - scroll_offset),
        )
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ContextSubmenuAim {
    pub origin: Point<Pixels>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ExportMenuSource {
    Resource(moeka_fs::path::ResourcePath),
    Tab(String),
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ContextMenuKind {
    SidebarSettings,
    AddWorkspace,
    RemoteCreate {
        parent: moeka_fs::path::ResourcePath,
        generation: u64,
    },
    FileTreeResource {
        resource: moeka_fs::path::ResourcePath,
        is_dir: bool,
        is_root: bool,
        generation: u64,
    },
    SidebarStarred {
        path: PathBuf,
    },
    SidebarSort {
        file_list: bool,
    },
    SidebarCreate,
    Format,
    FormatHeading,
    FormatMore,
    FrontMatterType {
        line: usize,
        pane_id: PaneId,
        tab_id: Option<String>,
        source: Arc<str>,
    },
    TableResize {
        table_start_line: usize,
    },
    Export {
        source: ExportMenuSource,
    },
    WikiLink,
    Tab {
        tab_id: String,
    },
    Image {
        pane_id: PaneId,
        tab_id: Option<String>,
        path: Option<PathBuf>,
        generation: u64,
    },
    Pdf {
        tab_id: String,
        content_id: usize,
        image: Option<(usize, usize)>,
    },
    Table {
        table_start_line: usize,
        row: usize,
        col: usize,
    },
    TableBorder {
        table_start_line: usize,
        is_column: bool,
        index: usize,
    },
    Terminal {
        tab_id: String,
    },
    TerminalTabCreate,
}

fn front_matter_type_icon(ty: front_matter::FrontMatterType) -> &'static str {
    use front_matter::FrontMatterType::*;
    match ty {
        Text | MultilineText | Empty => "assets/icons/format/front-matter-text.svg",
        Checkbox => FMT_TODO_SVG,
        Date => FMT_DATE_TIME_SVG,
        DateTime => HISTORY_SVG_PATH,
        List => FMT_LIST_SVG,
        Number => "assets/icons/format/front-matter-number.svg",

        Object => TABLE_GRID_SVG,
        Raw => FMT_CODE_SVG,
    }
}

#[derive(Clone)]
pub(crate) enum TableDragState {
    DraggingColumn {
        table_start_line: usize,
        source_indices: Vec<usize>,
        current_x: f32,
    },
    DraggingRow {
        table_start_line: usize,
        source_indices: Vec<usize>,
        current_y: f32,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct EditorScrollbarDragState {
    pub start_position_y: f32,
    pub start_thumb_top: f32,
    pub position_y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CodeBlockHorizontalScrollbarGeometry {
    pub start_line: usize,
    pub track_bounds: Bounds<Pixels>,
    pub thumb_bounds: Bounds<Pixels>,
    pub track_travel: f32,
    pub max_scroll: f32,
}

#[derive(Clone, Copy)]
pub(crate) struct CodeBlockHorizontalScrollbarOverlayGeometry {
    pub track_left: f32,
    pub track_top: f32,
    pub track_width: f32,
    pub track_height: f32,
    pub thumb_left: f32,
    pub thumb_width: f32,
    pub thumb_height: f32,
    pub opacity: f32,
}

#[derive(Clone, Copy)]
pub(crate) struct CodeBlockHorizontalScrollbarDragState {
    pub start_line: usize,
    pub start_position_x: f32,
    pub start_thumb_left: f32,
    pub track_travel: f32,
    pub max_scroll: f32,
}

fn code_block_horizontal_scrollbar_target_opacity(
    active_line: Option<usize>,
    hovered_line: Option<usize>,
    dragging: bool,
    normal_opacity: f32,
    hover_opacity: f32,
) -> f32 {
    let Some(active_line) = active_line else {
        return 0.0;
    };
    if hovered_line == Some(active_line) || dragging {
        hover_opacity
    } else {
        normal_opacity
    }
}

#[cfg(test)]
#[test]
fn code_block_horizontal_scrollbar_follows_editor_hover_targets() {
    assert_eq!(
        code_block_horizontal_scrollbar_target_opacity(None, None, false, 0.2, 0.3),
        0.0
    );
    assert_eq!(
        code_block_horizontal_scrollbar_target_opacity(Some(4), None, false, 0.2, 0.3),
        0.2
    );
    assert_eq!(
        code_block_horizontal_scrollbar_target_opacity(Some(4), Some(4), false, 0.2, 0.3),
        0.3
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SidebarSortMode {
    CreatedDesc,
    CreatedAsc,
    NameAsc,
    NameDesc,
    Type,
}

impl SidebarSortMode {
    pub(crate) fn label_key(self) -> crate::i18n::TextKey {
        match self {
            Self::CreatedDesc => crate::i18n::TextKey::SortCreatedDesc,
            Self::CreatedAsc => crate::i18n::TextKey::SortCreatedAsc,
            Self::NameAsc => crate::i18n::TextKey::SortNameAsc,
            Self::NameDesc => crate::i18n::TextKey::SortNameDesc,
            Self::Type => crate::i18n::TextKey::SortType,
        }
    }
}

/// Whether FileList items show the extracted document title or the file name.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileListDisplayMode {
    Title,
    FileName,
}

impl FileListDisplayMode {
    pub(crate) fn label_key(self) -> crate::i18n::TextKey {
        match self {
            Self::Title => crate::i18n::TextKey::FileListShowTitle,
            Self::FileName => crate::i18n::TextKey::FileListShowFileName,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum FormatMenuAction {
    Cut,
    Copy,
    Paste,
    Heading1,
    Heading2,
    Heading3,
    Heading4,
    Heading5,
    Heading6,
    Paragraph,
    EditImageDescription,
    EditImageUrl,
    DeleteImage,
    SelectImageFile,
    Bold,
    Italic,
    Strikethrough,
    Underline,
    InlineCode,
    Highlight,
    CodeBlock,
    HorizontalRule,
    Quote,
    UnorderedList,
    OrderedList,
    Todo,
    Link,
    WikiLink,
    Image,
    Table,
    DateTime,
    Superscript,
    Subscript,
    Footnote,
    CalloutTip,
}

#[derive(Clone)]
pub(crate) enum SidebarEditMode {
    Rename {
        path: PathBuf,
        editor: gpui::Entity<crate::text_input::TextInput>,
    },
    RenameStarred {
        path: PathBuf,
        editor: gpui::Entity<crate::text_input::TextInput>,
    },
    CreateFile {
        parent: PathBuf,
        editor: gpui::Entity<crate::text_input::TextInput>,
    },
    CreateDir {
        parent: PathBuf,
        editor: gpui::Entity<crate::text_input::TextInput>,
    },
}

impl SidebarEditMode {
    pub fn editor(&self) -> &gpui::Entity<crate::text_input::TextInput> {
        match self {
            Self::Rename { editor, .. }
            | Self::RenameStarred { editor, .. }
            | Self::CreateFile { editor, .. }
            | Self::CreateDir { editor, .. } => editor,
        }
    }

    pub fn text(&self, cx: &gpui::App) -> String {
        self.editor().read(cx).text().to_string()
    }
}

#[derive(Clone)]
pub(crate) struct FileClipboard {
    pub paths: Vec<PathBuf>,
    pub is_cut: bool,
}

#[derive(Clone)]
pub(crate) struct ResourceClipboard {
    pub resources: Vec<moeka_fs::path::ResourcePath>,
    pub is_cut: bool,
}

#[derive(Clone)]
pub(crate) struct MultiCursorClipboard {
    pub serialized_text: String,
    pub segments: Vec<String>,
}

// ── Sidebar drag-and-drop types ─────────────────────────────────────

#[derive(Clone)]
pub(crate) struct DraggedSidebarItems {
    pub paths: Vec<PathBuf>,
}

/// Files dragged between local and SSH trees; each carries its filesystem.
#[derive(Clone)]
pub(crate) struct DraggedResources {
    pub resources: Vec<moeka_fs::path::ResourcePath>,
}

pub(crate) struct DraggedSidebarItemsView {
    pub label: String,
    pub count: usize,
    pub style: crate::style::DragPreviewStyle,
    pub cursor_offset: gpui::Point<gpui::Pixels>,
}

impl Render for DraggedSidebarItemsView {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut Context<Self>,
    ) -> impl gpui::IntoElement {
        let text = if self.count > 1 {
            format!("{} (+{})", self.label, self.count - 1)
        } else {
            self.label.clone()
        };
        crate::ui::surface::drag_preview(&self.style, self.cursor_offset, text)
    }
}

// ── Tab drag-and-drop types ─────────────────────────────────────────

#[derive(Clone)]
pub(crate) struct WorkspaceSearchMatch {
    pub line_number: usize,
    pub line_text: String,
    pub match_start: usize,
    pub match_end: usize,
    pub byte_offset: usize,
    pub byte_end: usize,
}

#[derive(Clone, Copy)]
pub(crate) struct WorkspaceSearchResume {
    pub next_line: usize,
    pub next_byte_offset: usize,
}

#[derive(Clone)]
pub(crate) struct WorkspaceSearchResult {
    pub path: PathBuf,
    pub matches: Vec<WorkspaceSearchMatch>,
    /// Set when the file was longer than the per-file scan budget.
    pub resume: Option<WorkspaceSearchResume>,
}

#[derive(Clone)]
pub(crate) struct QuickOpenResult {
    pub path: PathBuf,
    pub score: i64,
    pub file_name_match_indices: Vec<usize>,
    pub path_match_indices: Vec<usize>,
}

#[derive(Clone)]
pub(crate) struct WorkspaceFileCandidate {
    pub path: PathBuf,
    pub relative_path: String,
    pub file_name: String,
}

#[derive(Clone)]
pub(crate) struct DraggedTab {
    pub tab_id: String,
    pub title: String,
    pub source_index: usize,
    pub source_pane_id: PaneId,
}

pub(crate) struct DraggedTabView {
    pub title: String,
    pub style: crate::style::DragPreviewStyle,
    pub cursor_offset: gpui::Point<gpui::Pixels>,
}

impl Render for DraggedTabView {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut Context<Self>,
    ) -> impl gpui::IntoElement {
        crate::ui::surface::drag_preview(&self.style, self.cursor_offset, self.title.clone())
    }
}

#[derive(Clone)]
#[allow(dead_code)]
pub(crate) enum DialogAction {
    CloseTabUnsaved {
        tab_id: String,
    },
    CloseRunningTerminal {
        tab_id: String,
    },
    SaveAndCloseTab {
        tab_id: String,
    },
    DeletePath {
        path: PathBuf,
    },
    DeletePaths {
        paths: Vec<PathBuf>,
    },
    DeleteResources {
        resources: Vec<moeka_fs::path::ResourcePath>,
        generation: u64,
    },
    RebindRemote {
        generation: u64,
    },
    InstallUpdate {
        update: PreparedUpdate,
    },
    FormatWholeDocument,
    DismissOnly,
}

#[derive(Clone)]
pub(crate) struct Dialog {
    pub title: String,
    pub message: String,
    pub save_label: Option<String>,
    pub confirm_label: String,
    pub cancel_label: String,
    #[allow(dead_code)]
    pub is_danger: bool,
    pub action: DialogAction,
}

impl Dialog {
    fn focusable_buttons(&self) -> Vec<usize> {
        let mut visible = Vec::with_capacity(3);
        if !self.cancel_label.is_empty() {
            visible.push(0);
        }
        visible.push(1);
        if self.save_label.is_some() {
            visible.push(2);
        }
        visible
    }
}

enum ClipboardPasteOutcome {
    NotHandled,
    Consumed,
}

/// Display info for a single buffer line.
#[derive(Clone)]
pub(crate) struct LineDisplayInfo {
    pub display_text: String,
    pub display_to_buffer: Vec<usize>,
    pub buffer_to_display: Vec<usize>,
    pub base_runs: Vec<gpui::TextRun>,
    pub font_size: f32,
    pub line_height: f32,
    pub visual_line_count: usize,
    pub wrapped_line: WrappedLine,
    pub wrap_width_px: Option<f32>,
    pub unwrapped_width_px: f32,
    pub wrap_boundary_upstream_xs: HashMap<usize, f32>,
    pub extra_height: f32,
    pub indent_px: f32,
    pub content_x: f32,
    pub horizontal_clip_right_x: Option<f32>,
    pub selection_padding_left_px: f32,
}

impl LineDisplayInfo {
    pub(crate) fn text_height(&self) -> f32 {
        if self.visual_line_count == 0 {
            0.0
        } else {
            f32::from(self.wrapped_line.size(gpui::px(self.line_height)).height)
        }
    }

    pub(crate) fn total_height(&self) -> f32 {
        self.text_height() + self.extra_height
    }
}

pub(crate) type LineDisplayCache = Vec<Option<Box<LineDisplayInfo>>>;

const LARGE_MARKDOWN_MIN_LINES: usize = 100_000;
const LARGE_MARKDOWN_CHUNK_LINES: usize = 128;
const LARGE_DOCUMENT_FRAME_BENCH_WARMUP: usize = 60;
const LARGE_DOCUMENT_FRAME_BENCH_SCROLL_FRAMES: usize = 240;
const LARGE_DOCUMENT_FRAME_BENCH_EDIT_FRAMES: usize = 120;

pub(crate) struct LargeDocumentFrameBench {
    output_path: PathBuf,
    frame: usize,
    last_frame: Option<Instant>,
    scroll_frame_intervals: Vec<Duration>,
    edit_frame_intervals: Vec<Duration>,
    frame_work_times: Vec<Duration>,
    minimap_frame_times: Vec<Duration>,
    minimap_max_marks: usize,
    minimap_initial_text_bottom: Option<f32>,
    minimap_initial_capture_height: Option<f32>,
    pending_visible_edit_scroll: Option<(f32, f32)>,
    visible_edit_samples: usize,
    visible_edit_max_scroll_delta: f32,
    minimap_drag_benchmark: bool,
    edit_times: Vec<Duration>,
    character_edit_times: Vec<Duration>,
    newline_edit_times: Vec<Duration>,
    newline_buffer_times: Vec<Duration>,
    newline_reparse_times: Vec<Duration>,
    newline_history_times: Vec<Duration>,
    delete_line_times: Vec<Duration>,
    delete_line_buffer_times: Vec<Duration>,
    delete_line_reparse_times: Vec<Duration>,
    reparse_prepare_times: Vec<Duration>,
    reparse_decorations_times: Vec<Duration>,
    reparse_outline_times: Vec<Duration>,
    reparse_line_display_times: Vec<Duration>,
    reparse_finalize_times: Vec<Duration>,
    selection_times: Vec<Duration>,
    scrollbar_jump_times: Vec<Duration>,
    history_times: Vec<Duration>,
    frame_work_started: Option<Instant>,
    pending_edit_offset: Option<usize>,
    pending_newline_offset: Option<usize>,
    pending_deleted_line: Option<(usize, String)>,
    syntax_view_samples: usize,
    syntax_view_misses: usize,
}

impl LargeDocumentFrameBench {
    fn from_env() -> Option<Self> {
        std::env::var_os("MOEKA_LARGE_DOCUMENT_BENCH").map(|path| Self {
            output_path: PathBuf::from(path),
            frame: 0,
            last_frame: None,
            scroll_frame_intervals: Vec::new(),
            edit_frame_intervals: Vec::new(),
            frame_work_times: Vec::new(),
            minimap_frame_times: Vec::new(),
            minimap_max_marks: 0,
            minimap_initial_text_bottom: None,
            minimap_initial_capture_height: None,
            pending_visible_edit_scroll: None,
            visible_edit_samples: 0,
            visible_edit_max_scroll_delta: 0.0,
            minimap_drag_benchmark: std::env::var_os("MOEKA_MINIMAP_DRAG_BENCH").is_some(),
            edit_times: Vec::new(),
            character_edit_times: Vec::new(),
            newline_edit_times: Vec::new(),
            newline_buffer_times: Vec::new(),
            newline_reparse_times: Vec::new(),
            newline_history_times: Vec::new(),
            delete_line_times: Vec::new(),
            delete_line_buffer_times: Vec::new(),
            delete_line_reparse_times: Vec::new(),
            reparse_prepare_times: Vec::new(),
            reparse_decorations_times: Vec::new(),
            reparse_outline_times: Vec::new(),
            reparse_line_display_times: Vec::new(),
            reparse_finalize_times: Vec::new(),
            selection_times: Vec::new(),
            scrollbar_jump_times: Vec::new(),
            history_times: Vec::new(),
            frame_work_started: None,
            pending_edit_offset: None,
            pending_newline_offset: None,
            pending_deleted_line: None,
            syntax_view_samples: 0,
            syntax_view_misses: 0,
        })
    }
}

#[derive(Clone, Default)]
pub(crate) struct LazyMarkdownDecorations {
    line_count: usize,
    parsed_chunks: Vec<bool>,
    fenced_code_spans: Option<Vec<Range<usize>>>,
}

impl LazyMarkdownDecorations {
    fn new(line_count: usize) -> Self {
        Self {
            line_count,
            parsed_chunks: vec![false; line_count.div_ceil(LARGE_MARKDOWN_CHUNK_LINES)],
            fenced_code_spans: None,
        }
    }

    fn is_parsed(&self, chunk: usize) -> bool {
        self.parsed_chunks.get(chunk).copied().unwrap_or(false)
    }

    fn mark_parsed(&mut self, chunk: usize) {
        if let Some(parsed) = self.parsed_chunks.get_mut(chunk) {
            *parsed = true;
        }
    }

    fn invalidate_range(&mut self, range: Range<usize>) {
        if range.is_empty() || self.parsed_chunks.is_empty() {
            return;
        }
        let first = range.start / LARGE_MARKDOWN_CHUNK_LINES;
        let last = range.end.saturating_sub(1) / LARGE_MARKDOWN_CHUNK_LINES;
        for chunk in first..=last.min(self.parsed_chunks.len().saturating_sub(1)) {
            self.parsed_chunks[chunk] = false;
        }
    }

    fn resize_after_structural_edit(
        &mut self,
        line_count: usize,
        start_line: usize,
        old_end_line_exclusive: usize,
        new_end_line_exclusive: usize,
    ) {
        self.line_count = line_count;
        let chunk_count = line_count.div_ceil(LARGE_MARKDOWN_CHUNK_LINES);
        self.parsed_chunks.resize(chunk_count, false);
        let first_invalid = start_line / LARGE_MARKDOWN_CHUNK_LINES;
        for parsed in self.parsed_chunks.iter_mut().skip(first_invalid) {
            *parsed = false;
        }

        let line_delta = new_end_line_exclusive as isize - old_end_line_exclusive as isize;
        if line_delta == 0 {
            return;
        }
        if self.fenced_code_spans.as_ref().is_some_and(|spans| {
            spans.iter().any(|span| {
                (start_line..old_end_line_exclusive).contains(&span.start)
                    || (start_line..old_end_line_exclusive).contains(&span.end.saturating_sub(1))
            })
        }) {
            self.fenced_code_spans = None;
            return;
        }
        if let Some(spans) = self.fenced_code_spans.as_mut() {
            for span in spans {
                if span.end <= start_line {
                    continue;
                }
                if span.start > start_line {
                    span.start = apply_offset_delta(span.start, line_delta);
                }
                span.end = apply_offset_delta(span.end, line_delta);
            }
        }
    }
}

pub(crate) fn new_lazy_markdown_decorations(
    line_count: usize,
) -> (Vec<LineDecoration>, LazyMarkdownDecorations) {
    let line_count = line_count.max(1);
    (
        (0..line_count).map(|_| LineDecoration::default()).collect(),
        LazyMarkdownDecorations::new(line_count),
    )
}

// Delimiter discovery only: the Markdown parser still validates the YAML mapping.
fn leading_front_matter_line_range(buffer: &Buffer) -> Option<Range<usize>> {
    let compact = match buffer.line_content(0).trim_start_matches('\u{feff}').trim() {
        "---" => false,
        "-" => true,
        _ => return None,
    };
    let end = (1..buffer.line_count())
        .find(|&line| {
            let source = buffer.line_content(line).trim_end();
            if compact {
                source == "-"
            } else {
                matches!(source, "---" | "...")
            }
        })
        .map_or(buffer.line_count(), |closing| closing + 1);
    Some(0..end)
}

pub(crate) fn parse_lazy_markdown_range(
    buffer: &Buffer,
    decorations: &mut Vec<LineDecoration>,
    lazy: &mut LazyMarkdownDecorations,
    range: Range<usize>,
) -> Option<Range<usize>> {
    if buffer.line_count() == 0 {
        return None;
    }

    let line_count = buffer.line_count();
    let reset = decorations.len() != line_count
        || lazy.line_count != line_count
        || lazy.parsed_chunks.len() != line_count.div_ceil(LARGE_MARKDOWN_CHUNK_LINES);
    if reset {
        eprintln!(
            "Synchronize lazy Markdown cache: buffer has {line_count} lines, decorations have {}, cache has {}",
            decorations.len(),
            lazy.line_count,
        );
        (*decorations, *lazy) = new_lazy_markdown_decorations(line_count);
    }
    let start = range.start.min(line_count.saturating_sub(1));
    let end = range.end.max(start + 1).min(line_count);
    let first_chunk = start / LARGE_MARKDOWN_CHUNK_LINES;
    let last_chunk = (end - 1) / LARGE_MARKDOWN_CHUNK_LINES;
    if (first_chunk..=last_chunk).all(|chunk| lazy.is_parsed(chunk)) {
        return None;
    }
    // Discover once per request, not once per chunk; internal blanks are not
    // parse boundaries for YAML scalars, sequences or nested mappings.
    let old_front_matter_end = decorations
        .first()
        .and_then(|decoration| decoration.table_info.as_ref())
        .filter(|table| table.is_front_matter)
        .map_or(0, |table| table.table_end_line.min(line_count));
    let front_matter_end = leading_front_matter_line_range(buffer)
        .map_or(old_front_matter_end, |span| {
            span.end.max(old_front_matter_end)
        });
    let mut changed_range = reset.then_some(0..line_count);
    if lazy.fenced_code_spans.is_none() {
        lazy.fenced_code_spans = Some(markdown::fenced_code_block_line_ranges(buffer.text()));
    }

    for chunk in first_chunk..=last_chunk {
        if lazy.is_parsed(chunk) {
            continue;
        }

        let core_start = chunk * LARGE_MARKDOWN_CHUNK_LINES;
        let core_end = ((chunk + 1) * LARGE_MARKDOWN_CHUNK_LINES).min(line_count);
        let mut parse_start = core_start;
        while parse_start > 0 && !buffer.line_content(parse_start - 1).trim().is_empty() {
            parse_start -= 1;
        }
        let mut parse_end = core_end;
        while parse_end < line_count && !buffer.line_content(parse_end).trim().is_empty() {
            parse_end += 1;
        }
        if let Some(fenced_code_spans) = lazy.fenced_code_spans.as_ref() {
            let first_candidate = fenced_code_spans.partition_point(|span| span.end <= core_start);
            for span in fenced_code_spans[first_candidate..]
                .iter()
                .take_while(|span| span.start < core_end)
            {
                parse_start = parse_start.min(span.start);
                parse_end = parse_end.max(span.end);
            }
        }

        if parse_start < front_matter_end {
            parse_start = 0;
            parse_end = parse_end.max(front_matter_end);
        }

        let byte_start = buffer.line_start(parse_start);
        let byte_end = if parse_end < line_count {
            buffer.line_start(parse_end)
        } else {
            buffer.len()
        };
        let mut parsed = if parse_start == 0 {
            markdown::parse_decorations(&buffer.text()[byte_start..byte_end])
        } else {
            markdown::parse_decorations_fragment(&buffer.text()[byte_start..byte_end])
        };
        if parse_start == 0 {
            fold::decorate_empty_front_matter(buffer, &mut parsed);
        }
        let expected_len = parse_end - parse_start;
        parsed.truncate(expected_len);
        parsed.resize_with(expected_len, LineDecoration::default);
        for decoration in &mut parsed {
            offset_decoration_positions(decoration, parse_start as isize, byte_start as isize);
        }
        decorations[parse_start..parse_end].clone_from_slice(&parsed);
        lazy.mark_parsed(chunk);
        // Whole-block expansion can fully cover other chunks. Mark them too so
        // a long frontmatter block is not reparsed for every requested chunk.
        let complete_end = if parse_end == line_count {
            line_count.div_ceil(LARGE_MARKDOWN_CHUNK_LINES)
        } else {
            parse_end / LARGE_MARKDOWN_CHUNK_LINES
        };
        for covered in parse_start.div_ceil(LARGE_MARKDOWN_CHUNK_LINES)..complete_end {
            lazy.mark_parsed(covered);
        }
        changed_range = Some(match changed_range {
            Some(changed) => changed.start.min(parse_start)..changed.end.max(parse_end),
            None => parse_start..parse_end,
        });
    }

    changed_range
}

fn should_use_lazy_markdown_reparse(line_count: usize, force_full_reparse: bool) -> bool {
    line_count >= LARGE_MARKDOWN_MIN_LINES && !force_full_reparse
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WordCharClass {
    Word,
    Cjk,
    Whitespace,
    Other,
}

#[derive(Clone, Copy)]
struct MultiCursorResolvedEdit {
    start: usize,
    cursor_after: usize,
    delta: isize,
    is_primary: bool,
    ordered_list_update: Option<bool>,
}

fn apply_offset_delta(offset: usize, delta: isize) -> usize {
    if delta >= 0 {
        offset.saturating_add(delta as usize)
    } else {
        offset.saturating_sub((-delta) as usize)
    }
}

fn table_separator_skip_offset(
    buffer: &Buffer,
    decorations: &[LineDecoration],
    offset: usize,
    downward: bool,
) -> Option<usize> {
    let (line, col) = buffer.offset_to_line_col(offset);
    let table = decorations.get(line)?.table_info.as_ref()?;
    if !table.is_separator || table.is_front_matter {
        return None;
    }
    let target = if downward {
        (line + 1 < buffer.line_count()).then_some(line + 1)?
    } else {
        line.checked_sub(1)?
    };
    Some(buffer.line_start(target) + col.min(buffer.line_content(target).len()))
}

fn front_matter_boolean_edit(
    buffer: &Buffer,
    decoration: &LineDecoration,
    line: usize,
) -> Option<(Range<usize>, &'static str)> {
    let info = decoration.front_matter.as_ref()?;
    if !matches!(
        info.value,
        crate::front_matter::FrontMatterValue::Boolean(_)
    ) {
        return None;
    }
    let token = buffer.line_content(line).get(info.value_range.clone())?;
    let replacement = front_matter::toggled_yaml_boolean(token)?;
    let start = buffer.line_start(line);
    Some((
        start + info.value_range.start..start + info.value_range.end,
        replacement,
    ))
}

fn offset_after_source_replacement(
    offset: usize,
    replaced: &Range<usize>,
    inserted_len: usize,
) -> usize {
    if offset <= replaced.start {
        offset
    } else if offset >= replaced.end {
        offset - (replaced.end - replaced.start) + inserted_len
    } else {
        replaced.start + (offset - replaced.start).min(inserted_len)
    }
}

fn remap_source_edit_positions(
    cursor: &mut Cursor,
    extra_cursors: &mut [Cursor],
    marked_range: &mut Option<Range<usize>>,
    extra_marked_ranges: &mut [Range<usize>],
    affinity: &mut Option<WrapBoundaryAffinity>,
    replaced: &Range<usize>,
    inserted_len: usize,
) {
    let adjust = |offset| offset_after_source_replacement(offset, replaced, inserted_len);
    for cursor in std::iter::once(cursor).chain(extra_cursors.iter_mut()) {
        cursor.offset = adjust(cursor.offset);
        cursor.anchor = adjust(cursor.anchor);
    }
    for range in marked_range
        .iter_mut()
        .chain(extra_marked_ranges.iter_mut())
    {
        *range = adjust(range.start)..adjust(range.end);
    }
    if let Some(affinity) = affinity.as_mut() {
        affinity.offset = adjust(affinity.offset);
    }
}

fn shift_line_after_transfer(
    old_line: usize,
    start_line: usize,
    old_end_line_exclusive: usize,
    new_end_line_exclusive: usize,
) -> usize {
    if old_line <= start_line {
        old_line
    } else if old_line <= old_end_line_exclusive {
        new_end_line_exclusive
    } else {
        let old_suffix_distance = old_line - old_end_line_exclusive;
        new_end_line_exclusive + old_suffix_distance
    }
}

/// Shifts the absolute line- and byte-offset fields stored in a
/// `LineDecoration` by the given deltas. Every other range a decoration carries
/// (inline spans, syntax ranges, display replacements, table cell ranges, …) is
/// stored relative to its own line, so only `block_preview` (absolute line
/// numbers and an absolute source byte range) and `table_info` (absolute line
/// numbers) need adjusting when decorations are spliced incrementally.
fn offset_decoration_positions(
    decoration: &mut LineDecoration,
    line_delta: isize,
    byte_delta: isize,
) {
    let shift_usize = |value: &mut usize, delta: isize| {
        if delta != 0 {
            *value = (*value as isize + delta).max(0) as usize;
        }
    };
    let Some(payload) = decoration.payload_mut() else {
        return;
    };
    if let Some(preview) = payload.block_preview.as_mut() {
        shift_usize(&mut preview.start_line, line_delta);
        shift_usize(&mut preview.end_line, line_delta);
        shift_usize(&mut preview.source_range.start, byte_delta);
        shift_usize(&mut preview.source_range.end, byte_delta);
    }
    if let Some(table_info) = payload.table_info.as_mut() {
        shift_usize(&mut table_info.table_start_line, line_delta);
        shift_usize(&mut table_info.table_end_line, line_delta);
    }
}

/// Pure core of incremental markdown decoration parsing. Given the pre-edit
/// decorations, the already-edited buffer, and the line/byte deltas of the edit,
/// returns a full set of decorations equivalent to a full `parse_decorations` of
/// the edited buffer — but built by re-parsing only the affected block window
/// and splicing it into the moved (not cloned) prefix/suffix. Returns `None`
/// when incremental parsing is unsafe and the caller must fall back to a full
/// parse. See `Editor::try_incremental_markdown_decorations` for the rationale
/// behind each guard.
fn compute_incremental_markdown_decorations(
    old_decorations: Vec<LineDecoration>,
    buffer: &Buffer,
    new_end_line_exclusive: usize,
    old_end_line_exclusive: usize,
    dirty_start_line: usize,
    dirty_end_line_exclusive: usize,
    byte_delta: isize,
) -> Result<(Vec<LineDecoration>, Range<usize>), &'static str> {
    let new_line_count = buffer.line_count();
    if new_line_count == 0 {
        return Err("empty_buffer");
    }

    let line_delta = new_end_line_exclusive as isize - old_end_line_exclusive as isize;
    let old_line_count = new_line_count as isize - line_delta;
    if old_line_count < 0 || old_decorations.len() != old_line_count as usize {
        return Err("decoration_len_mismatch");
    }

    let mut win_start = dirty_start_line.min(new_line_count);
    let mut win_end = dirty_end_line_exclusive.min(new_line_count);
    if win_start >= win_end {
        return Err("empty_window");
    }

    // Grow the window up/down to blank-line boundaries so a multi-line paragraph
    // (and any inline span that spans a soft newline) is parsed whole.
    let max_window_growth = MAX_INCREMENTAL_WINDOW_LINES;
    while win_start > 0
        && win_end - win_start < max_window_growth
        && !buffer.line_content(win_start - 1).trim().is_empty()
    {
        win_start -= 1;
    }
    while win_end < new_line_count
        && win_end - win_start < max_window_growth
        && !buffer.line_content(win_end).trim().is_empty()
    {
        win_end += 1;
    }
    // If the surrounding block has no blank-line boundary within the growth
    // budget, we cannot safely parse it in isolation.
    if win_end - win_start >= max_window_growth {
        return Err("no_block_boundary");
    }

    // Not worth incremental work (and front-matter/global concerns apply) if the
    // window now spans essentially the whole document.
    if win_start == 0 && win_end == new_line_count {
        return Err("window_spans_document");
    }

    if old_decorations
        .first()
        .and_then(|decoration| decoration.table_info.as_ref())
        .is_some_and(|table| table.is_front_matter && win_start < table.table_end_line)
        || leading_front_matter_line_range(buffer).is_some_and(|span| win_start < span.end)
        || (win_start == 0
            && matches!(
                buffer.line_content(0).trim_start_matches('\u{feff}').trim(),
                "---" | "-"
            ))
    {
        return Err("window_touches_front_matter");
    }

    let window_len = win_end - win_start;

    // The line just above the window must be a true block boundary. A blank line
    // can still live *inside* a fenced code block, so consult the old decoration
    // (identity-mapped because `win_start <= start_line`) and bail if we'd cut a
    // code block.
    if win_start > 0 {
        if let Some(above) = old_decorations.get(win_start - 1) {
            if matches!(
                above.block_type,
                BlockType::CodeBlock | BlockType::CodeBlockFence
            ) {
                return Err("window_starts_in_code_block");
            }
        }
    }

    // Map the new-coords window end back to old-coords to know which slice of the
    // existing decorations is replaced.
    let old_win_end = win_end as isize - line_delta;
    if old_win_end < win_start as isize || old_win_end > old_decorations.len() as isize {
        return Err("old_window_out_of_range");
    }
    let old_win_end = old_win_end as usize;

    // Byte range of the window in the already-edited buffer.
    let byte_start = buffer.line_start(win_start);
    let byte_end = if win_end < new_line_count {
        buffer.line_start(win_end)
    } else {
        buffer.len()
    };
    let buffer_text = buffer.text();
    if byte_start > byte_end || byte_end > buffer_text.len() {
        return Err("byte_range_invalid");
    }
    let window_text = &buffer_text[byte_start..byte_end];

    // Multi-line block math (`$$ … $$`) can straddle the window edge and its
    // delimiters pair across arbitrary distance, so re-parsing a window that
    // contains one in isolation is unsafe. A bare `$` (inline math or currency)
    // is *not* a hazard: inline math produces no decoration. Reference links and
    // footnotes are handled below by prepending their definitions, so they no
    // longer force a full parse.
    if window_text.contains("$$") {
        return Err("window_has_block_math");
    }
    // A non-leading window must not begin with a front-matter delimiter, or the
    // sub-parse would misread it as front matter.
    if win_start > 0 {
        let first_line = buffer.line_content(win_start);
        let first_trimmed = first_line.trim();
        if first_trimmed == "---" || first_trimmed == "+++" {
            return Err("window_starts_front_matter");
        }
    }

    // Reference-style link/image definitions (`[label]: …`) and footnote
    // definitions (`[^label]: …`) may live anywhere in the document, yet a
    // *usage* inside the window needs its definition present for pulldown to
    // resolve it as a link/footnote rather than literal text. Collect every
    // definition outside the window and prepend it to the window text so the
    // isolated parse resolves identically to a full-document parse. A definition
    // merely *present* in the window is harmless (it renders as block metadata),
    // and the edit itself never touches reference syntax here — the dirty-range
    // pre-guard returns no transfer for edits containing `]:`, `[^`, or `][` —
    // so no out-of-window usage's rendering can change.
    //
    // A reference *usage* always contains `[`, so when the window has none we
    // can skip the whole-document definition scan and the combined re-parse.
    // This is the dominant cost on large files (every Enter/delete in plain
    // prose would otherwise rebuild and re-parse a prefix of all definitions),
    // so the `[`-free fast path keeps ordinary editing cheap.
    let definition_prefix = if window_text.contains('[') {
        collect_reference_definition_prefix(buffer, win_start, win_end, window_text)
    } else {
        String::new()
    };
    let prefix_byte_len = definition_prefix.len();
    let prefix_line_count = definition_prefix
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count();

    let mut window_decorations = if definition_prefix.is_empty() {
        markdown::parse_decorations(window_text)
    } else {
        let combined = format!("{definition_prefix}{window_text}");
        let mut combined_decorations = markdown::parse_decorations(&combined);
        // Drop the prepended definition lines; the remainder lines up with the
        // real window content.
        if combined_decorations.len() < prefix_line_count {
            return Err("prefix_parse_short");
        }
        combined_decorations.drain(0..prefix_line_count);
        combined_decorations
    };

    // `parse_decorations` can emit a trailing phantom line when the slice ends in
    // a newline; normalize to exactly `window_len` entries.
    if window_decorations.len() > window_len {
        window_decorations.truncate(window_len);
    } else {
        while window_decorations.len() < window_len {
            window_decorations.push(LineDecoration::default());
        }
    }
    // Make the (combined-relative) absolute fields global. Combined line
    // `prefix_line_count + i` and combined byte `prefix_byte_len + b` map to the
    // real window line `win_start + i` / byte `byte_start + b`, so the deltas
    // subtract the prepended prefix.
    let line_offset = win_start as isize - prefix_line_count as isize;
    let byte_offset = byte_start as isize - prefix_byte_len as isize;
    for decoration in &mut window_decorations {
        offset_decoration_positions(decoration, line_offset, byte_offset);
    }

    // Splice in place; `Vec::splice` moves the unchanged prefix/suffix, never
    // cloning the ~100k lines a full parse would rebuild.
    let mut result = old_decorations;
    result.splice(win_start..old_win_end, window_decorations);

    // Shift absolute positions in the untouched suffix by the edit deltas.
    if line_delta != 0 || byte_delta != 0 {
        for decoration in result.iter_mut().skip(win_start + window_len) {
            offset_decoration_positions(decoration, line_delta, byte_delta);
        }
    }

    if result.len() != new_line_count {
        return Err("result_len_mismatch");
    }
    Ok((result, win_start..win_end))
}

/// Upper bound on how far the incremental window may grow when searching for a
/// blank-line block boundary. Edits inside a contiguous non-blank block larger
/// than this fall back to a full parse rather than re-parsing an unbounded
/// window (which would defeat the point of going incremental).
const MAX_INCREMENTAL_WINDOW_LINES: usize = 512;

/// Returns `true` if `trimmed` (a leading-whitespace-trimmed line) is a
/// reference-style link/image definition (`[label]: …`) or a footnote
/// definition (`[^label]: …`). Such lines must be visible to pulldown for any
/// usage referencing the same label to resolve, even when the usage is in a
/// re-parsed window and the definition is not.
fn is_reference_definition_line(trimmed: &str) -> bool {
    if !trimmed.starts_with('[') {
        return false;
    }
    match trimmed.find(']') {
        // Need a non-empty label and a `:` immediately after the closing `]`.
        Some(close) => close > 1 && trimmed[close + 1..].starts_with(':'),
        None => false,
    }
}

/// Collects every reference/footnote definition line that lies *outside* the
/// `[win_start, win_end)` line range **and whose label is actually referenced
/// inside the window**, each terminated with a newline and the whole block
/// followed by a blank line so it parses as standalone block metadata when
/// prepended to the window text. Definitions inside the window are skipped
/// because they are already part of `window_text`.
///
/// Filtering by referenced label is essential on large documents: a file with
/// thousands of definitions would otherwise prepend and re-parse all of them on
/// every keystroke (a full-document-sized parse), even though the window
/// usually references at most a handful. Over-inclusion would only be a minor
/// slowdown (extra definitions render as harmless metadata that is dropped),
/// and every reference syntax (`[label]`, `[text][label]`, `[label][]`,
/// `[^label]`) embeds the label literally in the usage, so a substring match
/// against the window never misses a needed definition.
fn collect_reference_definition_prefix(
    buffer: &Buffer,
    win_start: usize,
    win_end: usize,
    window_text: &str,
) -> String {
    let window_lower = window_text.to_lowercase();
    let mut prefix = String::new();
    let line_count = buffer.line_count();
    for line in 0..line_count {
        if line >= win_start && line < win_end {
            continue;
        }
        let content = buffer.line_content(line);
        let trimmed = content.trim_start();
        if !is_reference_definition_line(trimmed) {
            continue;
        }
        let Some(label) = reference_definition_label(trimmed) else {
            continue;
        };
        // Match the label only when it appears as an actual bracketed usage in
        // the window (`[label]`, `[text][label]`, `[label][]`, or `[^label]`),
        // not as a bare substring. A bare-substring test over-includes on
        // footnote-heavy documents — a window containing the digit "1" would
        // pull in `[^1]`, `[^10]`, … turning the prepend+re-parse into a
        // full-document-sized parse (the source of the multi-hundred-ms spikes).
        // Over-inclusion is otherwise harmless, so a conservative empty-label
        // definition is always kept.
        let referenced = label.is_empty() || {
            let bracketed = format!("[{}]", label.to_lowercase());
            let footnote = format!("[^{}]", label.to_lowercase());
            window_lower.contains(&bracketed) || window_lower.contains(&footnote)
        };
        if referenced {
            prefix.push_str(content);
            prefix.push('\n');
        }
    }
    if !prefix.is_empty() {
        // Trailing blank line separates the definition block from the window so
        // pulldown does not fold the first window line into the last definition.
        prefix.push('\n');
    }
    prefix
}

/// Extracts the label of a reference/footnote definition line (the text between
/// the leading `[` and the matching `]`, with any footnote `^` prefix removed).
/// Assumes `trimmed` already satisfies `is_reference_definition_line`.
fn reference_definition_label(trimmed: &str) -> Option<&str> {
    let close = trimmed.find(']')?;
    let inner = &trimmed[1..close];
    Some(inner.strip_prefix('^').unwrap_or(inner))
}

fn markdown_decoration_is_plain_text(decoration: &LineDecoration) -> bool {
    matches!(decoration.block_type, BlockType::Normal)
        && decoration.block_contexts.is_empty()
        && decoration.callout_kind.is_none()
        && decoration.inline_spans.is_empty()
        && decoration.syntax_ranges.is_empty()
        && decoration.display_replacements.is_empty()
        && decoration.block_preview.is_none()
        && decoration.highlight_spans.is_empty()
        && decoration.superscript_spans.is_empty()
        && decoration.subscript_spans.is_empty()
        && decoration.wiki_links.is_empty()
        && decoration.footnote_references.is_empty()
        && decoration.footnote_definition_label.is_none()
        && decoration.table_info.is_none()
        && decoration.code_language.is_none()
        && decoration.image_path.is_none()
}

fn markdown_plain_edit_can_change_inline_delimiter_flanking(
    _inserted_text: &str,
    line_before_edit: &str,
) -> bool {
    line_before_edit.chars().any(|ch| {
        matches!(
            ch,
            '#' | '*'
                | '_'
                | '`'
                | '~'
                | '['
                | ']'
                | '('
                | ')'
                | '!'
                | '<'
                | '>'
                | '|'
                | ':'
                | '-'
                | '+'
                | '='
                | '\\'
                | '$'
                | '^'
        )
    })
}

fn finalize_multi_cursor_edits(
    mut edits: Vec<MultiCursorResolvedEdit>,
) -> (Vec<(usize, bool)>, Vec<(usize, bool)>) {
    edits.sort_by(|a, b| a.start.cmp(&b.start));

    let mut cumulative_delta = 0isize;
    let mut cursor_positions = Vec::with_capacity(edits.len());
    let mut ordered_list_updates = Vec::new();

    for edit in edits {
        let final_pos = apply_offset_delta(edit.cursor_after, cumulative_delta);
        cursor_positions.push((final_pos, edit.is_primary));
        if let Some(preserve_current_number) = edit.ordered_list_update {
            ordered_list_updates.push((final_pos, preserve_current_number));
        }
        cumulative_delta += edit.delta;
    }

    (cursor_positions, ordered_list_updates)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PendingPreviewReveal {
    pub(crate) scroll_offset: f32,
}

pub(crate) struct PendingHistoryTransaction {
    before_view: history_store::SnapshotViewState,
    merge_with_previous: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TableCursorGeometry {
    pub(crate) offset: usize,
    pub(crate) paint_bounds: Bounds<Pixels>,
    pub(crate) content_top: f32,
    pub(crate) row_height: f32,
}

impl TableCursorGeometry {
    fn from_paint(
        offset: usize,
        paint_bounds: Bounds<Pixels>,
        _visual_row: usize,
        row_bounds: Range<f32>,
        viewport_top: f32,
        painted_scroll: f32,
    ) -> Self {
        Self {
            offset,
            paint_bounds,
            // Bind the row to this paint's origin, not a prefix-height cache
            // that may already contain measurements from a later layout.
            content_top: row_bounds.start - viewport_top + painted_scroll,
            row_height: row_bounds.end - row_bounds.start,
        }
    }

    fn vertical_bounds(self) -> (f32, f32) {
        let top = self.content_top;
        (top, top + self.row_height)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PendingTypingScrollGuard {
    pub(crate) line: usize,
    pub(crate) cursor_offset: usize,
    pub(crate) viewport_height: f32,
    pub(crate) scroll_offset: f32,
}

/// Anchors a clicked line to its current on-screen position so that a focus
/// change which re-folds/expands content above it does not make the view jump.
/// Captured at click time (old layout) and reconciled after the next layout.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ClickScrollAnchor {
    pub(crate) line: usize,
    pub(crate) rel_y_before: f32,
    pub(crate) scroll_before: f32,
}

pub(crate) struct PendingLineDisplayTransfer {
    cached_lines: LineDisplayCache,
    folded_anchor_offsets: Vec<(usize, usize)>,
    folded_image_anchor_offsets: Vec<(usize, usize)>,
    fit_width_image_anchor_offsets: Vec<(usize, usize)>,
    start_line: usize,
    replaced_start_line: bool,
    fold_line_swap: Option<usize>,
    replaced_start_offset: usize,
    replaced_end_offset: usize,
    inserted_len: usize,
    old_end_line_exclusive: usize,
    new_end_line_exclusive: usize,
    dirty_start_line: usize,
    dirty_end_line_exclusive: usize,
    markdown_plain_decoration_transfer: bool,
    force_full_markdown_reparse: bool,
    /// Net change in buffer byte length caused by the edit
    /// (`inserted_text.len() - replaced_range.len()`). Used to shift the
    /// absolute byte offsets stored in suffix `block_preview` ranges when
    /// splicing decorations incrementally.
    byte_delta: isize,
}

fn stable_preview_layout_context(
    before: &LineDecoration,
    after: &LineDecoration,
    old_line: usize,
    new_line: usize,
) -> bool {
    let (Some(old_preview), Some(new_preview)) =
        (before.block_preview.as_ref(), after.block_preview.as_ref())
    else {
        return false;
    };
    if old_preview.cache_key != new_preview.cache_key
        || old_preview.kind != new_preview.kind
        || old_preview.is_anchor != new_preview.is_anchor
        || old_preview.start_line as isize - old_line as isize
            != new_preview.start_line as isize - new_line as isize
        || old_preview.end_line as isize - old_line as isize
            != new_preview.end_line as isize - new_line as isize
    {
        return false;
    }
    // The parser shifts absolute source ranges after edits before the preview;
    // that does not change the cached visual height or line-local layout.
    let mut normalized = before.clone();
    if let Some(preview) = normalized.block_preview.as_mut() {
        preview.source_range = new_preview.source_range.clone();
        preview.start_line = new_preview.start_line;
        preview.end_line = new_preview.end_line;
    }
    normalized == *after
}

fn stable_markdown_layout_context(
    decorations: &[LineDecoration],
    line: usize,
) -> Option<[Option<LineDecoration>; 3]> {
    let decoration = decorations.get(line)?;
    if decoration.block_type != BlockType::Normal
        || !decoration.block_contexts.is_empty()
        || decoration.table_info.is_some()
        || decoration.block_preview.is_some()
    {
        return None;
    }
    Some([
        line.checked_sub(1)
            .and_then(|previous| decorations.get(previous))
            .cloned(),
        Some(decoration.clone()),
        decorations.get(line + 1).cloned(),
    ])
}

impl PendingLineDisplayTransfer {
    fn apply(mut self, new_line_count: usize) -> LineDisplayCache {
        let replace_start = self.start_line.min(self.cached_lines.len());
        let replace_end = self
            .old_end_line_exclusive
            .min(self.cached_lines.len())
            .max(replace_start);
        let inserted_line_count = self.new_end_line_exclusive.saturating_sub(self.start_line);
        if replace_end - replace_start == inserted_line_count {
            for line in &mut self.cached_lines[replace_start..replace_end] {
                *line = None;
            }
        } else {
            self.cached_lines.splice(
                replace_start..replace_end,
                std::iter::repeat_with(|| None).take(inserted_line_count),
            );
        }

        if self.cached_lines.len() > new_line_count {
            self.cached_lines.truncate(new_line_count);
        } else if self.cached_lines.len() < new_line_count {
            self.cached_lines.resize_with(new_line_count, || None);
        }

        let dirty_start = self.dirty_start_line.min(new_line_count);
        let dirty_end = self.dirty_end_line_exclusive.min(new_line_count);
        for line_idx in dirty_start..dirty_end {
            self.cached_lines[line_idx] = None;
        }

        self.cached_lines
    }

    /// Splice default (plain) decorations over the edited line range. Shared
    /// by code/text tabs and by markdown edits that provably stay plain text;
    /// `code_language` tags the inserted lines for syntax highlighting.
    fn apply_plain_decoration_transfer(
        &self,
        decorations: &mut Vec<LineDecoration>,
        code_language: Option<&str>,
    ) {
        let replace_start = self.start_line.min(decorations.len());
        let replace_end = self.old_end_line_exclusive.min(decorations.len());
        let inserted_line_count = self.new_end_line_exclusive.saturating_sub(self.start_line);
        let mut default_decoration = LineDecoration::default();
        if let Some(language) = code_language {
            default_decoration.code_language = Some(language.to_string());
        }

        if replace_end - replace_start == inserted_line_count {
            for decoration in &mut decorations[replace_start..replace_end] {
                *decoration = default_decoration.clone();
            }
        } else {
            decorations.splice(
                replace_start..replace_end,
                (0..inserted_line_count).map(move |_| default_decoration.clone()),
            );
        }
        if code_language.is_none() {
            let line_delta =
                self.new_end_line_exclusive as isize - self.old_end_line_exclusive as isize;
            if line_delta != 0 || self.byte_delta != 0 {
                for decoration in decorations
                    .iter_mut()
                    .skip(replace_start + inserted_line_count)
                {
                    offset_decoration_positions(decoration, line_delta, self.byte_delta);
                }
            }
        }
        if decorations.is_empty() {
            decorations.push(LineDecoration::default());
        }
    }
}

fn restore_stable_layout_lines<T>(
    layout: &mut [Option<T>],
    retained: impl IntoIterator<Item = (usize, T)>,
) {
    for (line, info) in retained {
        if let Some(slot) = layout.get_mut(line) {
            *slot = Some(info);
        }
    }
}

fn invalidate_cached_line_entries<T>(cache: &mut [Option<T>], lines: &[usize]) {
    for &line in lines {
        if let Some(entry) = cache.get_mut(line) {
            *entry = None;
        }
    }
}

fn line_display_transfer_line_bounds(
    buffer: &Buffer,
    replaced_range: &Range<usize>,
    inserted_text: &str,
) -> (usize, usize, usize) {
    let start = replaced_range.start.min(buffer.len());
    let end = replaced_range.end.min(buffer.len());
    let start_line = buffer.offset_to_line_col(start).0;
    let end_probe = end
        .saturating_sub(usize::from(end > start))
        .min(buffer.len());
    let old_end_line = buffer.offset_to_line_col(end_probe).0;
    let mut old_end_line_exclusive = old_end_line + 1;

    if end > start && end < buffer.len() {
        let end_line = buffer.offset_to_line_col(end).0;
        if end_line > old_end_line && end == buffer.line_start(end_line) {
            old_end_line_exclusive = (end_line + 1).min(buffer.line_count());
        }
    }

    let new_line_count = inserted_text.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let new_end_line_exclusive = start_line + new_line_count;

    (start_line, old_end_line_exclusive, new_end_line_exclusive)
}

fn list_indent_width_for_source(decoration: &LineDecoration, source: &str) -> Option<usize> {
    match decoration.block_type {
        BlockType::OrderedList => Some(3),
        BlockType::TaskList(_) => {
            let quote = markdown::blockquote_prefix_len(source);
            let body = source[quote..].trim_start_matches([' ', '\t']);
            Some(if markdown::ordered_list_prefix_len(body) > 0 {
                3
            } else {
                2
            })
        }
        BlockType::UnorderedList => Some(2),
        BlockType::Normal | BlockType::Blockquote if decoration.table_info.is_none() => {
            let quote = markdown::blockquote_prefix_len(source);
            let content = source[quote..].trim_start_matches([' ', '\t']);
            let column = source.len() - content.len();
            if decoration
                .protected_ranges
                .iter()
                .any(|range| range.contains(&column))
            {
                return None;
            }
            (markdown::ordered_list_prefix_len(content) > 0).then_some(3)
        }
        _ => None,
    }
}

fn ordered_list_near_line(decorations: &[LineDecoration], line: usize) -> bool {
    (line.saturating_sub(1)
        ..=line
            .saturating_add(1)
            .min(decorations.len().saturating_sub(1)))
        .any(|line| {
            decorations.get(line).is_some_and(|decoration| {
                decoration.block_type == BlockType::OrderedList
                    || (matches!(decoration.block_type, BlockType::TaskList(_))
                        && decoration
                            .block_contexts
                            .contains(&markdown::BlockContext::OrderedList))
            })
        })
}

fn markdown_plain_structural_edit_is_safe(
    buffer: &Buffer,
    decorations: &[LineDecoration],
    replaced_range: &Range<usize>,
    inserted_text: &str,
    start_line: usize,
    old_end_line_exclusive: usize,
) -> bool {
    if !inserted_text.contains('\n') && old_end_line_exclusive == start_line.saturating_add(1) {
        return false;
    }
    if old_end_line_exclusive > decorations.len()
        || !decorations[start_line..old_end_line_exclusive]
            .iter()
            .all(markdown_decoration_is_plain_text)
    {
        return false;
    }

    let region_start = buffer.line_start(start_line);
    let region_end = if old_end_line_exclusive < buffer.line_count() {
        buffer.line_start(old_end_line_exclusive)
    } else {
        buffer.len()
    };
    if replaced_range.start < region_start || replaced_range.end > region_end {
        return false;
    }

    let mut edited = String::with_capacity(
        region_end - region_start - (replaced_range.end - replaced_range.start)
            + inserted_text.len(),
    );
    edited.push_str(&buffer.text()[region_start..replaced_range.start]);
    edited.push_str(inserted_text);
    edited.push_str(&buffer.text()[replaced_range.end..region_end]);
    edited.split('\n').all(markdown_plain_line_is_safe)
}

fn markdown_plain_line_is_safe(line: &str) -> bool {
    if line.starts_with('\t') || line.starts_with("    ") || line.ends_with("  ") {
        return false;
    }
    if line.chars().any(|ch| {
        matches!(
            ch,
            '#' | '*'
                | '_'
                | '`'
                | '~'
                | '['
                | ']'
                | '('
                | ')'
                | '!'
                | '<'
                | '>'
                | '|'
                | ':'
                | '-'
                | '+'
                | '='
                | '\\'
                | '$'
                | '&'
        )
    }) {
        return false;
    }

    let trimmed = line.trim_start_matches([' ', '\t']);
    crate::markdown::ordered_list_prefix_len(trimmed) == 0
}

#[derive(Default)]
struct SparseLineGeometry {
    line_count: usize,
    default_height: f64,
    measured_deltas: BTreeMap<usize, f64>,
    block_delta_tree: Vec<f64>,
}

impl SparseLineGeometry {
    fn reset(&mut self, line_count: usize, default_height: f64) {
        self.line_count = line_count;
        self.default_height = default_height;
        self.measured_deltas.clear();
        let block_count = line_count.div_ceil(SPARSE_LINE_GEOMETRY_BLOCK_LINES);
        self.block_delta_tree.clear();
        self.block_delta_tree.resize(block_count + 1, 0.0);
    }

    fn ensure_dimensions(&mut self, line_count: usize, default_height: f64) {
        if self.line_count != line_count || (self.default_height - default_height).abs() > 0.01 {
            self.reset(line_count, default_height);
        }
    }

    fn add_block_delta(&mut self, block: usize, delta: f64) {
        let mut index = block + 1;
        while index < self.block_delta_tree.len() {
            self.block_delta_tree[index] += delta;
            index += index & index.wrapping_neg();
        }
    }

    fn set_measured_height(&mut self, line: usize, height: f64) {
        if line >= self.line_count {
            return;
        }
        let next_delta = height - self.default_height;
        let previous_delta = self.measured_deltas.remove(&line).unwrap_or(0.0);
        let stored_delta = if next_delta.abs() > 0.01 {
            self.measured_deltas.insert(line, next_delta);
            next_delta
        } else {
            0.0
        };
        self.add_block_delta(
            line / SPARSE_LINE_GEOMETRY_BLOCK_LINES,
            stored_delta - previous_delta,
        );
    }

    fn clear_range(&mut self, range: Range<usize>) {
        let removed: Vec<(usize, f64)> = self
            .measured_deltas
            .range(range)
            .map(|(&line, &delta)| (line, delta))
            .collect();
        for (line, delta) in removed {
            self.measured_deltas.remove(&line);
            self.add_block_delta(line / SPARSE_LINE_GEOMETRY_BLOCK_LINES, -delta);
        }
    }

    fn clear_range_preserving_fold(&mut self, range: Range<usize>, hidden: Option<Range<usize>>) {
        self.clear_range(range.clone());
        if let Some(hidden) = hidden {
            for line in range.start.max(hidden.start)..range.end.min(hidden.end) {
                self.set_measured_height(line, 0.0);
            }
        }
    }

    fn splice_lines(
        &mut self,
        start_line: usize,
        old_end_line_exclusive: usize,
        new_end_line_exclusive: usize,
        new_line_count: usize,
        default_height: f64,
    ) {
        let line_delta = new_end_line_exclusive as isize - old_end_line_exclusive as isize;
        let expected_old_line_count = (new_line_count as isize - line_delta).max(0) as usize;
        if self.line_count != expected_old_line_count
            || (self.default_height - default_height).abs() > 0.01
        {
            self.reset(new_line_count, default_height);
            return;
        }
        let previous = std::mem::take(&mut self.measured_deltas);
        self.line_count = new_line_count;
        self.block_delta_tree.clear();
        self.block_delta_tree.resize(
            new_line_count.div_ceil(SPARSE_LINE_GEOMETRY_BLOCK_LINES) + 1,
            0.0,
        );

        for (line, delta) in previous {
            let mapped = if line < start_line {
                Some(line)
            } else if line >= old_end_line_exclusive {
                Some((line as isize + line_delta).max(0) as usize)
            } else {
                None
            };
            let Some(mapped) = mapped else {
                continue;
            };
            if mapped >= new_line_count {
                continue;
            }
            self.measured_deltas.insert(mapped, delta);
            self.add_block_delta(mapped / SPARSE_LINE_GEOMETRY_BLOCK_LINES, delta);
        }
    }

    fn block_delta_before(&self, block: usize) -> f64 {
        let mut index = block.min(self.block_delta_tree.len().saturating_sub(1));
        let mut total = 0.0;
        while index > 0 {
            total += self.block_delta_tree[index];
            index &= index - 1;
        }
        total
    }

    fn delta_before_line(&self, line: usize) -> f64 {
        let line = line.min(self.line_count);
        let block = line / SPARSE_LINE_GEOMETRY_BLOCK_LINES;
        let block_start = block * SPARSE_LINE_GEOMETRY_BLOCK_LINES;
        self.block_delta_before(block)
            + self
                .measured_deltas
                .range(block_start..line)
                .map(|(_, delta)| *delta)
                .sum::<f64>()
    }

    fn y_offset(&self, line: usize, padding_top: f64) -> f64 {
        let line = line.min(self.line_count);
        padding_top + line as f64 * self.default_height + self.delta_before_line(line)
    }

    fn line_at_y(&self, y: f64, padding_top: f64) -> usize {
        if self.line_count == 0 {
            return 0;
        }
        let mut low = 0usize;
        let mut high = self.line_count;
        while low < high {
            let mid = (low + high) / 2;
            if self.y_offset(mid + 1, padding_top) <= y {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        low.min(self.line_count.saturating_sub(1))
    }
}

#[derive(Default)]
pub(crate) struct LineGeometryCacheState {
    prefix_y_offsets: Vec<f32>,
    sparse: SparseLineGeometry,
}

// ── EditorView ──────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct CodeBlockDisplayOverride {
    pub(crate) line_numbers: Option<bool>,
    pub(crate) word_wrap: Option<bool>,
    pub(crate) horizontal_offset: f32,
    pub(crate) max_horizontal_offset: f32,
}

const NON_MARKDOWN_HORIZONTAL_SCROLL_TARGET: usize = usize::MAX;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct EditorHorizontalScrollState {
    pub(crate) offset: f32,
    pub(crate) max_offset: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodeBlockDisplayAction {
    LineNumbers,
    WordWrap,
}

pub struct EditorView {
    /// The SSH workspace the remote sidebar, search and tabs currently operate on.
    pub(crate) remote_workspace: Option<remote::RemoteWorkspace>,
    /// Other connected SSH workspaces. They keep their connection but do not
    /// watch or refresh until one is swapped into `remote_workspace`.
    pub(crate) parked_remote_workspaces: Vec<remote::RemoteWorkspace>,
    pub(crate) remote_connect_epoch: u64,
    pub(crate) remote_workspace_active: bool,
    /// The SSH workspace view on screen; `None` while a local workspace's is.
    pub(crate) live_view: Option<PathBuf>,
    pub(crate) ssh_restore: Option<config_store::SshRestore>,
    pub(crate) ssh_restore_more: Vec<config_store::SshRestore>,
    pub(super) ssh_restore_error: Option<String>,
    /// Failures of the background-restored workspaces, keyed by destination and root.
    pub(super) ssh_restore_errors: HashMap<String, String>,
    pub(crate) remote_documents: HashMap<String, remote::RemoteDocument>,
    pub(crate) remote_input: Option<remote::RemoteInput>,
    remote_input_button_focus: [gpui::FocusHandle; 2],
    pub(crate) remote_sidebar_edit: Option<remote::RemoteSidebarEditMode>,
    pub(crate) remote_generation: u64,
    pub(crate) remote_input_generation: u64,
    pub(crate) remote_search_generation: u64,
    pub(crate) remote_watch_generation: u64,
    pub(crate) remote_saves_inflight: HashSet<String>,
    pub(crate) remote_opens_inflight: HashSet<moeka_fs::path::ResourcePath>,
    pdf_views: HashMap<String, gpui::Entity<pdf_view::PdfView>>,
    pdf_search_counts: HashMap<String, usize>,
    pub buffer: Buffer,
    pub cursor: Cursor,
    pub(crate) extra_cursors: Vec<Cursor>,
    pub(crate) window_focus_handle: FocusHandle,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) embedded_editor: bool,
    pub(crate) session_persistence_enabled: bool,
    /// Layout-accurate content height recorded during element prepaint, used
    /// by embedded containers so their measured height never
    /// oscillates between estimated and shaped layouts while typing.
    pub(crate) embedded_content_height: Cell<f32>,
    /// Read-only embedded editors follow the newest content
    /// while the view rests at the bottom; scrolling up detaches, scrolling
    /// back to the bottom re-attaches.
    pub(crate) embedded_stick_to_bottom: bool,
    pub(crate) embedded_read_only: bool,
    pub(crate) theme_kind: ThemeKind,
    pub(crate) editor_theme_mode: EditorThemeMode,
    pub(crate) theme: Theme,
    pub(crate) styles: crate::style::Styles,
    pub(crate) decorations: Vec<LineDecoration>,
    pub(crate) lazy_markdown_decorations: Option<LazyMarkdownDecorations>,
    pub(crate) source_syntax_context: RefCell<input_ime::SourceContextCache>,
    pub(crate) markdown_outline_index: RefCell<Option<MarkdownOutlineIndex>>,
    pub(crate) markdown_outline_build_task: Option<(usize, Task<()>)>,
    pub(crate) markdown_outline_epoch: usize,
    pub(crate) large_document_frame_bench: Option<LargeDocumentFrameBench>,
    pub(crate) scroll_offset: f32,
    pub(crate) minimap_state: minimap::MinimapState,
    minimap_motion: minimap::MinimapMotion,
    minimap_motion_epoch: usize,
    minimap_motion_task: Option<Task<()>>,
    pub(crate) is_selecting: bool,
    pub(crate) vertical_move_goal_x: Option<f32>,
    pub(crate) last_scroll_cursor_visual_x: Option<f32>,
    pub(crate) wrap_boundary_affinity: Option<WrapBoundaryAffinity>,
    pub(crate) line_display_info: LineDisplayCache,
    pub(crate) shaped_text_cache: RefCell<element::ShapedTextCache>,
    pub(crate) table_layout_cache: RefCell<element::TableLayoutCache>,
    pub(crate) last_minimap_snapshot_signature: Cell<Option<u64>>,
    pub(crate) visible_line_geometry: Vec<(usize, f32, f32)>,
    pub(crate) visible_geometry_viewport: Option<(Point<Pixels>, f32)>,
    pub(crate) painted_ime_caret: Option<input_entity::PaintedImeCaret>,
    pub(crate) occurrence_reveal: Option<search::OccurrenceReveal>,
    pending_line_display_transfer: Option<PendingLineDisplayTransfer>,
    pub(crate) pending_code_fence: Option<(usize, String)>,
    line_display_trim_update_counter: Cell<usize>,
    line_geometry_cache_dirty: Cell<bool>,
    line_geometry_cache: RefCell<LineGeometryCacheState>,
    indent_guide_step_cache_dirty: Cell<bool>,
    indent_guide_step_cache: Cell<usize>,
    pub(crate) layout_dirty: bool,
    pub(crate) pending_scroll_to_cursor: bool,
    pub(crate) pending_center_cursor_in_view: bool,
    pub(crate) pending_center_cursor_in_view_immediately: bool,
    /// Frames left to re-affirm a centered cursor while geometry settles.
    pub(crate) center_cursor_confirm_frames: u8,
    /// Last text removed by KillToLineEnd (ctrl-k); pasted back by Yank.
    pub(crate) kill_ring: Option<String>,
    pub(crate) pending_preview_reveal: Option<PendingPreviewReveal>,
    pub(crate) fold_scroll_guard: Option<f32>,
    pub(crate) pending_typing_scroll_guard: Option<PendingTypingScrollGuard>,
    pub(crate) pending_click_anchor: Option<ClickScrollAnchor>,
    pub(crate) document_mode_scroll_anchor: Option<DocumentModeScrollAnchor>,
    pub(crate) pending_history_transaction: Option<PendingHistoryTransaction>,
    /// Cache key of the generated preview currently shown in code (edit) mode,
    /// tracked so the rendered view (zoom/pan) can be reset whenever the cursor
    /// enters or leaves a preview's source, i.e. on every edit↔render switch.
    pub(crate) code_mode_preview_key: Option<String>,
    /// Debounced live re-raster of the chart/formula being edited in code view.
    /// The in-edit raster is frozen on each keystroke; this rebuilds it once
    /// typing settles so the render updates live without jittering per keystroke.
    pub(crate) generated_preview_rerender_task: Option<Task<()>>,
    pub(crate) generated_preview_rerender_pending: bool,
    pub(crate) last_viewport_height: f32,
    pub(crate) last_viewport_width: f32,
    // Cursor blink state
    pub(crate) cursor_opacity: f32,
    pub(crate) blink_epoch: usize,
    /// Mirrors the conditions under which the caret is actually painted; the
    /// blink loop repaints the whole view tree, so it must idle otherwise.
    pub(crate) cursor_blink_allowed: bool,
    // IME preedit state
    pub(crate) marked_range: Option<Range<usize>>,
    pub(crate) extra_marked_ranges: Vec<Range<usize>>,
    pub(crate) ime_composition_snapshot: Option<EditorSnapshot>,
    pub(crate) fold_ime_cancellation: input_entity::FoldImeCancellation,
    pub(crate) checkbox_areas: Vec<(gpui::Bounds<Pixels>, usize)>,
    pub(crate) front_matter_type_areas: Vec<(gpui::Bounds<Pixels>, usize)>,
    pub(crate) front_matter_text_areas: Vec<input::FrontMatterTextHit>,
    pub(crate) front_matter_delete_areas: Vec<(gpui::Bounds<Pixels>, usize, usize)>,
    pub(crate) front_matter_list_scroll_areas: Vec<(gpui::Bounds<Pixels>, usize, f32)>,
    pub(crate) front_matter_list_scroll_offsets: HashMap<usize, f32>,
    pub(crate) front_matter_group_focus: Vec<(Range<usize>, bool, bool)>,
    pub(crate) front_matter_group_geometry_dirty: bool,
    pub(crate) front_matter_columns: Option<front_matter_layout::Columns>,

    pub(crate) hovering_checkbox: bool,
    pub(crate) hovering_checkbox_line: Option<usize>,
    pub(crate) hovering_checkbox_bounds: Option<Bounds<Pixels>>,
    pub(crate) image_click_areas: Vec<(gpui::Bounds<Pixels>, usize)>,
    pub(crate) active_image_bounds: Option<gpui::Bounds<Pixels>>,
    pub(crate) image_preview_zoom_areas: Vec<(gpui::Bounds<Pixels>, usize)>,
    pub(crate) image_preview_fit_width_areas: Vec<(gpui::Bounds<Pixels>, usize)>,
    pub(crate) generated_preview_click_areas: Vec<(gpui::Bounds<Pixels>, usize)>,
    pub(crate) generated_preview_image_areas: Vec<(gpui::Bounds<Pixels>, usize)>,
    pub(crate) generated_preview_zoom_areas: Vec<(gpui::Bounds<Pixels>, usize)>,
    pub(crate) generated_preview_action_areas:
        Vec<(gpui::Bounds<Pixels>, usize, GeneratedPreviewAction)>,
    pub(crate) preview_overlay_action_areas: Vec<(gpui::Bounds<Pixels>, GeneratedPreviewAction)>,
    pub(crate) hovering_image_preview_line: Option<usize>,
    pub(crate) hovering_generated_preview_line: Option<usize>,
    pub(crate) hovering_generated_preview_zoom_line: Option<usize>,
    pub(crate) hovering_generated_preview_action: Option<(usize, GeneratedPreviewAction)>,
    pub(crate) hovering_preview_overlay_action: Option<GeneratedPreviewAction>,
    pub(crate) generated_preview_actions_visible_line: Option<usize>,
    pub(crate) generated_preview_actions_opacity: f32,
    pub(crate) generated_preview_actions_opacity_target: f32,
    pub(crate) generated_preview_actions_opacity_epoch: usize,
    pub(crate) generated_preview_actions_opacity_task: Option<Task<()>>,
    pub(crate) code_block_hover_areas: Vec<(gpui::Bounds<Pixels>, usize)>,
    pub(crate) code_block_copy_areas: Vec<(gpui::Bounds<Pixels>, usize)>,
    pub(crate) code_block_display_action_areas:
        Vec<(gpui::Bounds<Pixels>, usize, CodeBlockDisplayAction)>,
    pub(crate) hovering_code_block_start: Option<usize>,
    pub(crate) hovering_code_block_copy_start: Option<usize>,
    pub(crate) hovering_code_block_display_action: Option<(usize, CodeBlockDisplayAction)>,
    pub(crate) code_block_horizontal_scrollbars: Vec<CodeBlockHorizontalScrollbarGeometry>,
    pub(crate) code_block_horizontal_scrollbar_hovered: Option<usize>,
    pub(crate) code_block_horizontal_scrollbar_visible_line: Option<usize>,
    pub(crate) code_block_horizontal_scrollbar_opacity: f32,
    pub(crate) code_block_horizontal_scrollbar_opacity_target: f32,
    pub(crate) code_block_horizontal_scrollbar_opacity_epoch: usize,
    pub(crate) code_block_horizontal_scrollbar_opacity_task: Option<Task<()>>,
    pub(crate) code_block_horizontal_scrollbar_thickness: f32,
    pub(crate) code_block_horizontal_scrollbar_thickness_target: f32,
    pub(crate) code_block_horizontal_scrollbar_thickness_epoch: usize,
    pub(crate) code_block_horizontal_scrollbar_thickness_task: Option<Task<()>>,
    pub(crate) code_block_horizontal_scrollbar_drag: Option<CodeBlockHorizontalScrollbarDragState>,
    pub(crate) pending_code_block_horizontal_scrollbar_drag_position: Option<Point<Pixels>>,
    pub(crate) code_block_horizontal_scrollbar_drag_task: Option<Task<()>>,
    pub(crate) copied_code_block_start: Option<usize>,
    pub(crate) code_block_copy_feedback_epoch: usize,
    pub(super) copied_export: Option<export::CopiedExport>,
    export_copy_feedback_epoch: usize,
    /// Table cell click areas: (bounds, table_start_line, visual_row, col)
    pub(crate) table_click_areas: Vec<(gpui::Bounds<Pixels>, usize, usize, usize)>,
    /// Table column handle areas: (bounds, table_start_line, col_index)
    pub(crate) table_column_border_segments: Vec<(gpui::Bounds<Pixels>, usize, usize)>,
    /// Table row handle areas: (bounds, table_start_line, visual_row)
    pub(crate) table_row_border_segments: Vec<(gpui::Bounds<Pixels>, usize, usize)>,
    /// Top-left table controls: (bounds, table_start_line).
    /// Blank-space hit areas beside a table: (bounds, boundary caret).
    pub(crate) table_boundary_caret_areas: Vec<(gpui::Bounds<Pixels>, TableBoundaryCaret)>,
    pub(crate) table_cursor_paint_bounds: Option<TableCursorGeometry>,
    pub(crate) table_cell_selection: Option<table_handles::TableCellSelection>,
    pub(crate) table_boundary_caret: Option<TableBoundaryCaret>,
    pub(crate) table_boundary_drag_origin: Option<TableBoundaryCaret>,
    /// Active table drag operation
    pub(crate) table_drag: Option<TableDragState>,
    pub(crate) table_handles: table_handles::TableHandles,
    pub(crate) table_border_segment_areas: Vec<(gpui::Bounds<Pixels>, usize, bool, usize)>,
    pub(crate) table_source: Option<table_source::TableSource>,
    /// Which table (by table_start_line) the mouse is hovering near (for handle visibility)
    pub(crate) hovering_table_start: Option<usize>,
    /// Which specific handle the mouse is over: (table_start_line, is_column, index)
    pub(crate) hovering_handle: Option<(usize, bool, usize)>,
    pub(crate) table_size_hover: Option<(usize, usize)>,
    /// Which specific handle is selected: (table_start_line, is_column, index)
    pub(crate) selected_handle: Option<(usize, bool, usize)>,
    pub(crate) image_cache: HashMap<String, Option<Arc<RenderImage>>>,
    pub(crate) retired_images: Vec<Arc<RenderImage>>,
    pub(crate) generated_preview_svg_cache: HashMap<String, Arc<str>>,
    pub(crate) mermaid_preview_worker: mermaid_worker::MermaidPreviewWorker,
    pub(crate) generated_preview_overlay_cache: HashMap<String, (u16, Arc<RenderImage>)>,
    pub(crate) generated_preview_views: HashMap<String, ImageViewState>,
    pub(crate) generated_preview_drag_state: Option<GeneratedPreviewDragState>,
    pub(crate) sidebar_root: PathBuf,
    pub(crate) workspace_states: HashMap<PathBuf, workspace::WorkspaceState>,
    pub(crate) swapped_workspace_root: Option<PathBuf>,
    pub(crate) focused_workspace_root: Option<PathBuf>,
    pub(crate) workspace_roots_scroll: ScrollHandle,
    pub(crate) workspace_strip_scroll: ScrollHandle,
    pub(crate) workspace_strip_order: Vec<workspace_strip::WorkspaceKey>,
    pub(crate) workspace_strip_drop_target: Option<(workspace_strip::WorkspaceKey, bool)>,
    pub(crate) workspace_drop_target: Option<(PathBuf, bool)>,
    pub(crate) workspace_drag_scroll: Option<Task<()>>,
    pub(crate) workspace_close: Option<workspace::WorkspaceClose>,
    pub(crate) expanded_dirs: HashSet<PathBuf>,
    pub(crate) pending_remote_expanded: HashMap<PathBuf, HashSet<String>>,
    pub(crate) last_save_directory: Option<PathBuf>,
    pub(crate) last_remote_save_directories: std::collections::BTreeMap<String, String>,
    /// All selected sidebar paths.
    pub(crate) selected_sidebar_paths: HashSet<PathBuf>,
    pub(crate) current_file_path: Option<PathBuf>,
    pub(crate) sidebar_error: Option<sidebar_tree::SidebarFsError>,
    pub(crate) tabs: Vec<OpenTab>,
    pub(crate) tab_layout_cache: HashMap<String, (LineDisplayCache, f32)>,
    pub(crate) tab_generated_preview_cache: HashMap<String, GeneratedPreviewTabCache>,
    pub(crate) active_tab_id: Option<String>,
    pub(crate) active_tab_index_cache: Cell<Option<usize>>,
    pub(crate) active_file_kind_cache: Option<FileKind>,
    pub(crate) next_tab_id: usize,
    pub(crate) preview_open_epoch: usize,
    // ── Split panes ─────────────────────────────────────────────────
    // NOTE: every per-document field of this struct must be listed in
    // `pane_state!` (src/editor/pane.rs) or its value will leak between panes.
    /// All panes, including the focused one (whose state slot is detached; its
    /// real state lives in this struct's root fields).
    pub(crate) panes: Vec<Pane>,
    /// Recursive split layout over `panes` (leaves are pane ids).
    pub(crate) pane_layout: PaneLayout,
    /// The pane that owns keyboard focus and the root document fields.
    pub(crate) focused_pane_id: PaneId,
    /// Set while `with_pane` has temporarily swapped a non-focused pane's
    /// state into the root fields.
    pub(crate) swapped_pane_id: Option<PaneId>,
    pub(crate) next_pane_id: PaneId,
    /// Screen bounds of each pane's editor content area from the last paint.
    pub(crate) pane_bounds: HashMap<PaneId, Bounds<Pixels>>,
    pub(crate) pane_editor_content_views: HashMap<PaneId, gpui::Entity<caret::EditorContentView>>,
    pub(crate) pane_caret_overlay_views: HashMap<PaneId, gpui::Entity<caret::CaretOverlayView>>,
    /// While a tab drag hovers a pane's content area: the hovered pane and the
    /// split direction (None = merge into that pane).
    pub(crate) tab_drag_split_target: Option<(PaneId, Option<SplitDirection>)>,
    /// Pane previewed by a split/move item in a tab or terminal context menu.
    pub(crate) context_menu_pane_target: Option<(PaneId, Option<SplitDirection>)>,
    /// An in-progress drag on a divider between two split children.
    pub(crate) pane_resize_drag: Option<PaneResizeDrag>,
    pub(crate) last_editor_left: f32,
    pub(crate) last_editor_width: f32,
    pub(crate) last_content_left: f32,
    pub(crate) last_text_width: f32,
    pub(crate) last_window_scale_factor: f32,
    pub(crate) content_origin: Point<Pixels>,
    pub(crate) last_stable_input_bounds: Option<Bounds<Pixels>>,
    pub(crate) pending_input_bounds: Option<Bounds<Pixels>>,
    pub(crate) preview_overlay: Option<PreviewOverlayState>,
    pub(crate) preview_overlay_press: Option<preview_overlay::PreviewOverlayPress>,
    pub(crate) preview_overlay_bounds: Option<Bounds<Pixels>>,
    pub(crate) preview_overlay_image_bounds: Option<Bounds<Pixels>>,
    pub(crate) last_mouse_down_target: Option<(Point<Pixels>, usize)>,
    pub(crate) selection_drag_has_moved: bool,
    pub(crate) context_menu: Option<ContextMenu>,
    context_menu_focus: crate::ui::interaction::FocusScope,
    preview_overlay_focus: crate::ui::interaction::FocusScope,
    quick_open_previous_focus: Option<gpui::WeakFocusHandle>,
    language_picker_previous_focus: Option<gpui::WeakFocusHandle>,
    context_menu_key_subscription: Option<gpui::Subscription>,
    workspace_menu_selected: Option<usize>,
    generic_menu: menus::GenericMenuState,
    format_toolbar_menu_origin: Option<(PaneId, Option<String>, String, usize)>,
    workspace_menu_action_selected: Option<menus::WorkspaceMenuAction>,
    workspace_menu_scroll: ScrollHandle,
    resource_menu_selected: Option<menus::ResourceMenuEntry>,
    tab_menu_selected: Option<menus::TabMenuAction>,
    resource_export_selected: Option<usize>,
    resource_export_scroll: ScrollHandle,
    pub(crate) suppress_next_editor_mouse_up: bool,
    pub(crate) context_submenu: Option<ContextMenuKind>,
    pub(crate) context_submenu_aim: Option<ContextSubmenuAim>,
    pub(crate) context_submenu_hovered: bool,
    pub(crate) format_context_menu_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(crate) format_heading_trigger_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(crate) format_more_trigger_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(crate) selection_toolbar_menu_hover: menus::SelectionToolbarMenuHover,
    pub(crate) table_adjustment_menu: menus::TableAdjustmentMenu,
    pub(crate) line_format_toolbar_geometries: Vec<selection_toolbar::LineFormatToolbarGeometry>,
    pub(crate) line_drag: Option<line_drag::LineDrag>,
    pub(crate) line_drag_scroll_task: Option<Task<()>>,
    pub(crate) line_drop_flash: Option<line_drag::LineDropFlash>,
    pub(crate) line_drop_flash_task: Option<Task<()>>,
    pub(crate) format_line_areas: Vec<(Bounds<Pixels>, usize)>,
    pub(crate) format_trigger_areas: Vec<(Bounds<Pixels>, usize)>,
    pub(crate) hovering_format_line: Option<usize>,
    pub(crate) hovering_format_trigger_line: Option<usize>,
    pub(crate) format_trigger_line: Option<usize>,
    pub(crate) line_format_toolbar_line: Option<usize>,
    pub(crate) line_format_toolbar_bounds: Option<Bounds<Pixels>>,
    pub(crate) line_format_toolbar_pinned_origin: Option<(usize, Point<Pixels>)>,
    pub(crate) inline_format_toolbar_geometry:
        Option<selection_toolbar::InlineFormatToolbarGeometry>,
    pub(crate) inline_format_toolbar_bounds: Option<Bounds<Pixels>>,
    pub(crate) inline_format_toolbar_pinned_origin: Option<(Point<Pixels>, f32)>,
    pub(crate) inline_format_toolbar_menu_open: bool,
    pub(crate) inline_format_toolbar_dismissed_selection: Option<(usize, usize)>,
    pub(crate) line_format_toolbar_hovered: bool,
    pub(crate) line_format_toolbar_opacity: f32,
    pub(crate) line_format_toolbar_opacity_target: f32,
    pub(crate) line_format_toolbar_animation_epoch: usize,
    pub(crate) line_format_toolbar_animation_task: Option<Task<()>>,
    pub(crate) format_trigger_opacity: f32,
    pub(crate) format_trigger_opacity_target: f32,
    pub(crate) format_trigger_animation_epoch: usize,
    pub(crate) format_trigger_animation_task: Option<Task<()>>,
    pub(crate) export_trigger_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(crate) context_menu_opacity: f32,
    pub(crate) context_menu_opacity_target: f32,
    pub(crate) context_menu_opacity_epoch: usize,
    pub(crate) context_menu_opacity_task: Option<Task<()>>,
    pub(crate) sidebar_edit: Option<SidebarEditMode>,
    pub(crate) sidebar_edit_blur_sub: Option<gpui::Subscription>,
    pub(crate) file_clipboard: Option<FileClipboard>,
    pub(crate) resource_clipboard: Option<ResourceClipboard>,
    pub(crate) chat_resource_snapshots: Vec<tempfile::TempDir>,
    pub(crate) multi_cursor_clipboard: Option<MultiCursorClipboard>,
    pub(crate) ui_scale: f32,
    #[cfg(target_os = "macos")]
    pub(crate) traffic_light_ui_scale: Option<f32>,
    #[cfg(not(target_os = "macos"))]
    pub(crate) window_is_maximized: bool,
    #[cfg(target_os = "linux")]
    pub(crate) client_side_window_decorations: bool,
    pub(crate) folded_sections: HashSet<usize>,
    pub(crate) folded_section_ends: HashMap<usize, usize>,
    pub(crate) folded_image_previews: HashSet<usize>,
    pub(crate) fit_width_image_previews: HashSet<usize>,
    pub(crate) generated_preview_keys: HashSet<String>,
    pub(crate) gutter_fold_areas: Vec<(gpui::Bounds<Pixels>, usize, bool)>,
    pub(crate) code_block_fold_hover_areas: Vec<gpui::Bounds<Pixels>>,
    pub(crate) line_diff: line_diff::TextLineDiff,
    pub(crate) line_diff_comparison: Option<line_diff::LineDiffComparison>,
    pub(crate) line_diff_selection: Option<line_diff::LineDiffSelection>,
    pub(crate) line_diff_reveal_started: Option<std::time::Instant>,
    pub(crate) line_diff_reveal_progress: f32,
    pub(crate) line_diff_reveal_from: f32,
    pub(crate) line_diff_reveal_target: f32,
    pub(crate) line_diff_selection_dragging: bool,
    pub(crate) line_diff_selection_layouts: Vec<element::LineDiffSelectionLayout>,
    pub(crate) line_diff_areas: Vec<(gpui::Bounds<Pixels>, usize)>,
    pub(crate) line_diff_restore_areas: Vec<(gpui::Bounds<Pixels>, usize)>,
    pub(crate) line_diff_hovered_hunk: Option<usize>,
    pub(crate) line_diff_preview_visual_rows: std::cell::RefCell<HashMap<usize, usize>>,
    pub(crate) line_diff_preview_data:
        std::cell::RefCell<HashMap<usize, Vec<line_diff::LineDiffPreviewLine>>>,
    pub(crate) line_diff_tab_id: Option<String>,
    pub(crate) line_diff_dirty: bool,
    pub(crate) image_edit_areas: Vec<(gpui::Bounds<Pixels>, usize)>,
    pub(crate) hovering_image_edit_line: Option<usize>,
    pub(crate) hovering_fold_line: Option<usize>,
    pub(crate) hovering_gutter_fold_area: bool,
    pub(crate) gutter_fold_reveal: f32,
    pub(crate) gutter_fold_reveal_target: f32,
    pub(crate) gutter_fold_reveal_epoch: usize,
    pub(crate) gutter_fold_reveal_task: Option<Task<()>>,
    pub(crate) image_drag_state: Option<ImageDragState>,
    pub(crate) command_held: bool,
    pub(crate) hovered_editor_position: Option<Point<Pixels>>,
    pub(crate) editor_scrollbar_hovered: bool,
    pub(crate) editor_scrollbar_revealed: bool,
    pub(crate) editor_scrollbar_opacity: f32,
    pub(crate) editor_scrollbar_opacity_target: f32,
    pub(crate) editor_scrollbar_opacity_epoch: usize,
    pub(crate) editor_scrollbar_opacity_task: Option<Task<()>>,
    pub(crate) editor_scrollbar_width: f32,
    pub(crate) editor_scrollbar_width_target: f32,
    pub(crate) editor_scrollbar_width_epoch: usize,
    pub(crate) editor_scrollbar_width_task: Option<Task<()>>,
    pub(crate) editor_scrollbar_idle_epoch: usize,
    pub(crate) editor_scrollbar_idle_task: Option<Task<()>>,
    pub(crate) editor_scrollbar_drag: Option<EditorScrollbarDragState>,
    pub(crate) pending_editor_scrollbar_drag_position: Option<Point<Pixels>>,
    pub(crate) editor_scrollbar_drag_task: Option<Task<()>>,
    pub(crate) panel_scrollbars: HashMap<PanelScrollbarKind, PanelScrollbarState>,
    pub(crate) sidebar_custom_width: Option<f32>,
    /// Time of the last grouped typing checkpoint, used to coalesce rapid
    /// single-character edits into a single undo step (time-interval grouping).
    pub(crate) last_typing_checkpoint_time: Option<Instant>,
    /// Predicted cursor offset after the last grouped typing checkpoint. A new
    /// edit is only coalesced if it continues contiguously from this offset.
    pub(crate) last_typing_checkpoint_offset: Option<usize>,
    pub(crate) sidebar_resizing: bool,
    pub(crate) sidebar_display_width: f32,
    pub(crate) sidebar_layout_width: f32,
    pub(crate) sidebar_width_target: f32,
    pub(crate) sidebar_width_epoch: usize,
    pub(crate) sidebar_width_task: Option<Task<()>>,
    pub(crate) heading_submenu_open: bool,
    pub(crate) slash_menu_start: Option<usize>,
    pub(crate) slash_menu_anchor: Option<SlashMenuAnchor>,
    pub(crate) slash_filter: String,
    pub(crate) wiki_link_start: Option<usize>,
    pub(crate) wiki_link_query: String,
    pub(crate) wiki_link_recent_results: Vec<WorkspaceFileCandidate>,
    pub(crate) wiki_link_search_results: Vec<QuickOpenResult>,
    pub(crate) remote_wiki_link_results: Vec<moeka_fs::path::ResourcePath>,
    pub(crate) wiki_link_recent_task: Option<Task<()>>,
    pub(crate) wiki_link_search_task: Option<Task<()>>,
    pub(crate) menu_selected_index: usize,
    pub(crate) sidebar_visible: bool,
    pub(crate) editor_left_aligned: bool,
    pub(crate) reading_mode: bool,
    pub(crate) source_mode: bool,
    pub(crate) source_word_wrap: bool,
    pub(crate) indent_settings: IndentSettings,
    pub(crate) tab_drag_candidate_id: Option<String>,
    pub(crate) tab_drag_press_position: Option<gpui::Point<gpui::Pixels>>,
    pub(crate) tab_dragging_id: Option<String>,
    pub(crate) recently_closed_tabs: Vec<OpenTab>,
    pub(crate) tab_navigation_history: Vec<TabNavigationTarget>,
    pub(crate) tab_navigation_index: usize,
    pub(crate) tab_navigation_suspended: bool,
    pub(crate) dialog: Option<Dialog>,
    dialog_focus: crate::ui::interaction::FocusScope,
    _dialog_key_interceptor: gpui::Subscription,
    pub(crate) notifications: Vec<notifications::Notification>,
    pub(crate) next_notification_id: usize,
    pub(crate) session_restore: session_store::SessionRestoreState,
    pub(crate) pending_close_tab_ids: Vec<String>,
    pub(crate) close_tab_return_to: Option<String>,
    /// Last selected sidebar path, which owns focus.
    pub(crate) focused_sidebar_path: Option<PathBuf>,
    pub(crate) suppress_next_sidebar_sync_path: Option<PathBuf>,
    /// Anchor for a contiguous Shift selection.
    pub(crate) sidebar_selection_anchor: Option<PathBuf>,
    pub(crate) sidebar_sort_mode: SidebarSortMode,
    pub(crate) file_list_display_mode: FileListDisplayMode,
    pub(crate) sidebar_starred_collapsed: bool,
    pub(crate) sidebar_starred_scroll_handle: ScrollHandle,
    pub(crate) focused_starred_path: Option<PathBuf>,
    /// Drag-hover target directory, used only for highlighting.
    pub(crate) sidebar_drag_hover_target: Option<PathBuf>,
    /// Drag-hover directory awaiting delayed expansion.
    pub(crate) sidebar_drag_expand_hover_dir: Option<PathBuf>,
    pub(crate) remote_drag_expand_hover_dir: Option<moeka_fs::path::ResourcePath>,
    /// Child hit position for the current drag move; prevents the tree from clearing hover in the same frame.
    pub(crate) sidebar_drag_child_hover_position: Option<(f32, f32)>,
    /// Autoscroll task for dragging near the visible sidebar edge.
    pub(crate) sidebar_drag_scroll_task: Option<Task<()>>,
    pub(crate) selection_drag_scroll_task: Option<Task<()>>,
    pub(crate) selection_drag_position: Option<Point<Pixels>>,
    pub(crate) suppress_fold_for_empty_selection_drag: bool,
    /// Delayed drag-hover expansion task.
    pub(crate) sidebar_drag_expand_task: Option<Task<()>>,
    pub(crate) remote_drag_expand_task: Option<Task<()>>,
    /// Directories automatically expanded on drag hover and eligible to collapse afterward.
    pub(crate) sidebar_drag_auto_expanded_dirs: HashSet<PathBuf>,
    pub(crate) remote_drag_auto_expanded_dirs: HashSet<moeka_fs::path::ResourcePath>,
    /// Shared so the render path can take a handle per frame instead of deep
    /// copying every entry (and its `PathBuf`) on each repaint.
    pub(crate) sidebar_items_cache: Rc<Vec<SidebarItem>>,
    sidebar_filter: sidebar_filter::SidebarFilter,
    sidebar_motion_view: Option<gpui::Entity<sidebar_motion::SidebarMotionView>>,
    sidebar_tree_motion: Option<sidebar_motion::TreeMotion>,
    sidebar_starred_motion: Option<sidebar_motion::StarredMotion>,
    sidebar_guide_cache: Option<(Rc<Vec<SidebarItem>>, Rc<Vec<HashSet<usize>>>)>,
    pub(crate) sidebar_items_dirty: bool,
    pub(crate) sidebar_directory_children:
        HashMap<PathBuf, Vec<sidebar_tree::SidebarDirectoryChild>>,
    pub(crate) sidebar_directory_loading: HashSet<PathBuf>,
    pub(crate) sidebar_directory_epoch: usize,
    pub(crate) sidebar_directory_refresh_pending: bool,
    /// Markdown file count directly inside each directory, shown as a badge
    /// next to FileTree directory rows while the FileList pane is open.
    pub(crate) sidebar_dir_file_counts: HashMap<PathBuf, usize>,
    pub(crate) sidebar_dir_file_counts_loading: HashSet<PathBuf>,
    pub(crate) sidebar_dir_file_counts_dirty: HashSet<PathBuf>,
    pub(crate) sidebar_scroll_handle: ScrollHandle,
    pub(crate) pending_sidebar_scroll_top: Rc<Cell<Option<f32>>>,
    pub(crate) pending_sidebar_scroll_anchor: Option<PendingSidebarScrollAnchor>,
    pub(crate) pending_sidebar_reveal_path: Option<PathBuf>,
    pub(crate) tab_bar_scroll_handle: ScrollHandle,
    /// FileList pane (right of the file tree): current directory and cached items.
    pub(crate) file_list_dir: PathBuf,
    pub(crate) file_list_items: Vec<FileListItem>,
    pub(crate) file_list_dirty: bool,
    pub(crate) file_list_loaded_dir: Option<PathBuf>,
    pub(crate) file_list_epoch: usize,
    pub(crate) file_list_task: Option<Task<()>>,
    pub(crate) file_list_detail_task: Option<Task<()>>,
    pub(crate) file_list_images: HashMap<file_list::FileListImageKey, Option<Arc<RenderImage>>>,
    pub(crate) file_list_link_index: Arc<std::sync::Mutex<Option<attachments::WorkspaceLinkIndex>>>,
    pub(crate) file_list_scroll_handle: ScrollHandle,
    pub(crate) pending_file_list_scroll_top: Rc<Cell<Option<f32>>>,
    pub(crate) file_list_custom_width: Option<f32>,
    pub(crate) file_list_visible: bool,
    pub(crate) file_list_display_width: f32,
    pub(crate) file_list_layout_width: f32,
    pub(crate) file_list_width_target: f32,
    pub(crate) file_list_width_epoch: usize,
    pub(crate) file_list_width_task: Option<Task<()>>,
    pub(crate) file_list_resizing: bool,
    pub(crate) file_list_resize_grab_offset_x: f32,
    /// A markdown file whose FileList item should be scrolled into view once
    /// the current directory's items finish loading (tab/FileTree linkage).
    pub(crate) file_list_pending_reveal_path: Option<PathBuf>,
    /// When set, the pending FileList reveal centers the row instead of only
    /// bringing it minimally into view ("reveal in tree" navigation).
    pub(crate) file_list_pending_reveal_centered: bool,
    /// True while the active `sidebar_edit` (create/rename input) should render
    /// inside the FileList pane instead of the file tree.
    pub(crate) sidebar_edit_in_file_list: bool,
    /// True when the currently open sidebar context menu was opened from a
    /// FileList item (used to route the follow-up rename/create input row).
    pub(crate) file_list_menu_origin: bool,
    pub(crate) workspaces: Vec<PathBuf>,
    pub(crate) _watcher_task: Option<Task<()>>,
    pub(crate) temp_save_tasks: HashMap<String, Task<()>>,
    pub(crate) temp_save_epochs: HashMap<String, usize>,
    pub(crate) auto_save_tasks: HashMap<String, Task<()>>,
    pub(crate) auto_save_epochs: HashMap<String, usize>,
    pub(crate) outline_rail_visible: bool,
    pub(crate) outline_rail_hovered: bool,
    pub(crate) outline_rail_clicked_active_line: Option<usize>,
    pub(crate) outline_rail_collapsed_heading_lines: HashSet<usize>,
    outline_tab_states: HashMap<String, outline::OutlineTabState>,
    pub(crate) outline_headings_cache: RefCell<Vec<outline::OutlineHeading>>,
    pub(crate) outline_headings_cache_dirty: Cell<bool>,
    pub(crate) outline_panel_layout_epoch: usize,
    pub(crate) outline_panel_layout_cache: RefCell<outline::OutlinePanelLayoutCache>,
    outline_fold_motion: RefCell<Option<outline::OutlineFoldMotion>>,
    pub(crate) outline_rail_previous_active_line: Cell<Option<usize>>,
    pub(crate) outline_rail_last_active_line: Cell<Option<usize>>,
    pub(crate) outline_rail_active_since: Cell<Option<Instant>>,
    pub(crate) outline_rail_hover_from: Cell<f32>,
    pub(crate) outline_rail_hover_target: Cell<f32>,
    pub(crate) outline_rail_hover_since: Cell<Option<Instant>>,
    /// Width (px, from the right viewport edge) occupied by the outline rail's
    /// interactive zone this frame, so toolbar-hover logic can treat hovering it
    /// as keep-visible. 0 when the rail is not shown.
    pub(crate) outline_rail_zone_from_right: Cell<f32>,
    pub(crate) info_panel_scroll_handle: ScrollHandle,
    pub(crate) info_panel_export_height: Rc<Cell<Option<f32>>>,
    pub(crate) outline_panel_scroll_handle: ScrollHandle,
    pub(crate) info_panel_cache_tab_id: Option<String>,
    pub(crate) info_panel_cache_result: Option<Option<Arc<info_panel::InfoPanelData>>>,
    pub(crate) info_panel_refresh_epoch: usize,
    pub(crate) info_panel_refresh_task: Option<Task<()>>,
    pub(crate) utility_panel: Option<RightUtilityPanel>,
    pub(crate) displayed_utility_panel: Option<RightUtilityPanel>,
    pub(crate) info_panel_custom_width: Option<f32>,
    pub(crate) outline_panel_custom_width: Option<f32>,
    pub(crate) utility_panel_resizing: bool,
    pub(crate) utility_panel_display_width: f32,
    pub(crate) utility_panel_layout_width: f32,
    pub(crate) utility_panel_width_target: f32,
    pub(crate) utility_panel_width_epoch: usize,
    pub(crate) utility_panel_width_task: Option<Task<()>>,
    pub(crate) theme_debugger_visible: bool,
    pub(crate) displayed_theme_debugger: bool,
    pub(crate) theme_debugger_display_width: f32,
    pub(crate) theme_debugger_width_target: f32,
    pub(crate) theme_debugger_width_epoch: usize,
    pub(crate) theme_debugger_width_task: Option<Task<()>>,
    pub(crate) theme_debugger_scroll_handle: ScrollHandle,
    pub(crate) theme_debugger_section: theme_debugger::ThemeDebuggerSection,
    pub(crate) theme_debugger_selected_field: ThemeColorField,
    pub(crate) theme_debugger_hex_editor: Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) theme_debugger_alpha_editor: Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) theme_debugger_drag_target: Option<theme_debugger::ThemeDebuggerDragTarget>,
    pub(crate) theme_debugger_sv_bounds:
        std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    pub(crate) theme_debugger_hue_bounds:
        std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    pub(crate) theme_debugger_alpha_bounds:
        std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    pub(crate) scroll_anim_epoch: usize,
    pub(crate) outline_navigation_epoch: Option<usize>,
    pub(crate) toolbar_hidden_by_scroll: bool,
    pub(crate) toolbar_corner_hovered: bool,
    pub(crate) toolbar_opacity: f32,
    pub(crate) toolbar_opacity_target: f32,
    pub(crate) toolbar_opacity_epoch: usize,
    pub(crate) toolbar_opacity_task: Option<Task<()>>,
    pub(crate) toolbar_hide_task: Option<Task<()>>,
    pub(crate) toolbar_corner_hide_task: Option<Task<()>>,
    pub(crate) last_window_width: f32,
    pub(crate) last_window_height: f32,

    // ── Buffer search state ─────────────────────────────────────────
    pub(crate) search_visible: bool,
    pub(crate) search_query: String,
    pub(crate) search_replace: String,
    pub(crate) search_replace_visible: bool,
    pub(crate) search_case_sensitive: bool,
    pub(crate) search_whole_word: bool,
    pub(crate) search_use_regex: bool,
    pub(crate) search_matches: Vec<std::ops::Range<usize>>,
    pub(crate) search_current_index: Option<usize>,
    /// False while a large buffer is still being scanned in slices, which is
    /// what makes the match counter climb instead of blocking on the full scan.
    pub(crate) search_scan_complete: bool,
    pub(crate) search_scan_epoch: u64,
    pub(crate) search_scan_buffer_len: usize,
    pub(crate) search_scan_task: Option<Task<()>>,
    pub(crate) search_query_editor: Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) search_replace_editor: Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) pending_editor_focus: bool,

    // ── Global workspace search state ───────────────────────────────
    pub(crate) workspace_search_visible: bool,
    workspace_search_disclosure: RefCell<Option<workspace_search::SearchDisclosure>>,
    workspace_search_display_width: f32,
    workspace_search_layout_width: f32,
    workspace_search_width_target: f32,
    workspace_search_width_epoch: usize,
    workspace_search_width_task: Option<Task<()>>,
    pub(crate) workspace_search_query: String,
    pub(crate) workspace_search_case_sensitive: bool,
    pub(crate) workspace_search_whole_word: bool,
    pub(crate) workspace_search_use_regex: bool,
    /// Path regexes narrowing which files the content search visits.
    pub(crate) workspace_search_filters_visible: bool,
    pub(crate) workspace_search_include: String,
    pub(crate) workspace_search_exclude: String,
    pub(crate) workspace_search_include_editor: Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) workspace_search_exclude_editor: Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) workspace_search_filter_error: bool,
    /// Result files fold their match rows when `collapse_all` differs from
    /// their membership in `collapse_toggled`.
    pub(crate) workspace_search_collapse_all: bool,
    pub(crate) workspace_search_collapse_toggled: HashSet<PathBuf>,
    pub(crate) workspace_search_results: Vec<WorkspaceSearchResult>,
    pub(crate) workspace_search_staging_results: Vec<WorkspaceSearchResult>,
    pub(crate) workspace_search_selected_match: Option<usize>,
    pub(crate) workspace_search_pending_navigation: Option<(usize, PathBuf, WorkspaceSearchMatch)>,
    pub(crate) workspace_search_highlight_path: Option<PathBuf>,
    pub(crate) workspace_search_highlight_ranges: Vec<std::ops::Range<usize>>,
    pub(crate) workspace_search_highlight_current_index: Option<usize>,
    pub(crate) outline_flash_highlight_path: Option<PathBuf>,
    pub(crate) outline_flash_highlight_ranges: Vec<std::ops::Range<usize>>,
    pub(crate) outline_flash_highlight_current_index: Option<usize>,
    pub(crate) outline_flash_epoch: usize,
    pub(crate) workspace_search_editor: Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) workspace_search_focus_sub: Option<gpui::Subscription>,
    pub(crate) workspace_search_blur_sub: Option<gpui::Subscription>,
    pub(crate) workspace_search_input_focused: bool,
    pub(crate) workspace_search_task: Option<Task<()>>,
    pub(crate) workspace_search_epoch: usize,
    pub(crate) workspace_search_pending_paths: Vec<PathBuf>,
    pub(crate) workspace_search_has_more: bool,
    /// Server-side search session behind the current SSH workspace search.
    pub(crate) workspace_search_remote: Option<remote::WorkspaceSearchRemote>,
    /// A search hit waiting for its remote file to finish opening.
    pub(crate) remote_pending_search_match:
        Option<(moeka_fs::path::ResourcePath, WorkspaceSearchMatch)>,
    pub(crate) workspace_search_scroll_handle: ScrollHandle,
    pub(crate) workspace_search_render_limit: usize,
    pub(crate) workspace_search_resizing: bool,
    /// tantivy candidate index for workspace search; built lazily in the
    /// background on first search and refreshed when the workspace changes.
    pub(crate) workspace_search_index: Option<std::sync::Arc<search_index::WorkspaceSearchIndex>>,
    pub(crate) workspace_search_index_task: Option<Task<()>>,
    pub(crate) workspace_search_index_epoch: usize,
    /// Workspace files changed since the index snapshot was built; always
    /// appended to index candidates so results never go stale.
    pub(crate) workspace_search_index_dirty_paths: HashSet<PathBuf>,

    // ── Quick open state ───────────────────────────────────────────
    pub(crate) quick_open_visible: bool,
    pub(crate) quick_open_query: String,
    pub(crate) quick_open_results: Vec<QuickOpenResult>,
    pub(crate) remote_quick_open_results: Vec<remote::RemoteQuickOpenResult>,
    pub(crate) remote_sidebar_filter_rows: Vec<(remote::RemoteDirectoryEntry, usize)>,
    pub(crate) remote_sidebar_filter_collapsed: HashSet<moeka_fs::path::ResourcePath>,
    pub(crate) remote_sidebar_filter_task: Option<Task<()>>,
    pub(crate) remote_sidebar_filter_epoch: usize,
    pub(crate) quick_open_selected_index: usize,
    pub(crate) quick_open_editor: Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) quick_open_task: Option<Task<()>>,
    pub(crate) quick_open_epoch: usize,
    pub(crate) quick_open_index_root: Option<PathBuf>,
    pub(crate) quick_open_file_index: Vec<PathBuf>,
    pub(crate) quick_open_scroll_handle: ScrollHandle,
    pub(crate) quick_open_render_limit: usize,
    pub(crate) command_palette_visible: bool,
    pub(crate) command_palette_query: String,
    pub(crate) command_palette_selected_index: usize,
    pub(crate) command_palette_editor: Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) command_palette_scroll_handle: ScrollHandle,
    pub(crate) command_palette_pending: Option<shortcut::CommandId>,
    command_origin: Option<commands::CommandOrigin>,
    command_focus_is_text_input: bool,
    #[cfg(target_os = "linux")]
    application_menu: Option<gpui::Entity<crate::ui::app_menu::AppMenu>>,
    #[cfg(target_os = "linux")]
    application_menu_alt_pending: bool,
    #[cfg(target_os = "linux")]
    application_menu_alt_down: bool,
    #[cfg(target_os = "linux")]
    clear_menu_origin_after_dispatch: bool,
    pending_command_focus_restore: bool,
    command_palette_pane_mode: bool,
    command_palette_workspace_mode: bool,
    command_palette_pending_pane: Option<PaneId>,
    pub(crate) language_picker_visible: bool,
    pub(crate) language_picker_mode: language_picker::LanguagePickerMode,
    pub(crate) language_picker_anchor: Option<Bounds<Pixels>>,
    pub(crate) status_bar_indent_button_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(crate) status_bar_language_button_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(crate) language_picker_query: String,
    pub(crate) language_picker_items: Vec<language_picker::LanguagePickerItem>,
    pub(crate) language_picker_selected_index: usize,
    pub(crate) language_picker_scroll_handle: ScrollHandle,
    pub(crate) language_picker_editor: Option<gpui::Entity<crate::text_input::TextInput>>,

    // ── Terminal tab state ─────────────────────────────────────────
    /// Per-terminal-tab runtime state keyed by `OpenTab::id`. Root-level (not
    /// part of the per-pane swap state) so terminal tabs can move between
    /// panes while their PTY sessions stay alive.
    pub(crate) terminal_tab_states: HashMap<String, chat_panel::TerminalTabState>,
    /// Terminal tab ids ordered from least to most recently focused.
    pub(crate) terminal_focus_history: Vec<String>,
    /// Terminal tab that should grab keyboard focus on the next render.
    pub(crate) pending_terminal_focus: Option<String>,
    pub(crate) pending_terminal_inputs: HashMap<String, Vec<u8>>,
    pub(crate) chat_terminal_cell_width_px: f32,
    pub(crate) chat_terminal_cell_height_px: f32,
    pub(crate) code_block_display_overrides:
        HashMap<String, HashMap<usize, CodeBlockDisplayOverride>>,
    pub(crate) non_markdown_horizontal_scroll_states: HashMap<String, EditorHorizontalScrollState>,

    // Settings panel state
    pub(crate) settings_scroll_handle: ScrollHandle,
    settings_header_scroll_handle: ScrollHandle,
    settings_variables_scroll_handle: ScrollHandle,
    pending_settings_section: Rc<Cell<Option<settings_panel::SettingsSection>>>,
    pub(crate) settings_theme_dark_mode: bool,
    pub(crate) settings_font_picker: Option<settings_panel::FontPickerState>,
    pub(crate) settings_font_picker_editor: Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) settings_font_size_editor: Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) settings_ui_font_size_editor: Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) settings_line_height_editor: Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) settings_letter_spacing_editor: Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) settings_editor_content_width_editor:
        Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) settings_stepper_blur_subscriptions: Vec<gpui::Subscription>,
    pub(crate) settings_attachment_folder_editor:
        Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) settings_terminal_command_args_editor:
        Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) settings_terminal_font_size_editor:
        Option<gpui::Entity<crate::text_input::TextInput>>,
    pub(crate) font_picker_trigger_position: Option<gpui::Point<gpui::Pixels>>,
    pub(crate) font_picker_button_bounds: std::collections::HashMap<
        (crate::editor::settings_panel::FontRole, usize),
        std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    >,
    pub(crate) cached_font_names: Option<Vec<String>>,
    pub(crate) update_state: UpdateState,
    pub(crate) update_task: Option<Task<()>>,
    pub(crate) update_poll_task: Option<Task<()>>,
    /// Set while a user-initiated check runs, so its outcome is reported.
    pub(crate) update_check_is_manual: bool,
    /// Last observed OS appearance, used to drive `ThemeMode::Auto`.
    pub(crate) system_appearance: Option<gpui::WindowAppearance>,
    pub(crate) window_is_fullscreen: bool,
    #[cfg(any(windows, test))]
    pub(super) last_native_window_title: Option<String>,
    pub(crate) ui_language: UiLanguage,
    pub(crate) app_settings: AppSettings,
    motion_overlays: motion::OverlayViews,
    panel_views: motion::PanelViews,
    presentation_window: Option<gpui::AnyWindowHandle>,
    theme_color_transition_pending: bool,
    system_reduced_motion: Option<bool>,
    motion_window_active: bool,
    system_motion_task: Option<Task<()>>,
    pub(crate) runtime_profiler: Option<profiler::RuntimeProfiler>,
    pub(crate) runtime_profile_mouse_move_events: u64,
    pub(crate) runtime_profile_render_frames: u64,
}

impl Drop for EditorView {
    fn drop(&mut self) {
        if !self.embedded_editor {
            self.flush_recovery_files();
            session_store::flush_session_writes();
        }
        self.stop_all_terminal_sessions();
        let diagnostics = self.runtime_profile_diagnostics();
        if let Some(profiler) = self.runtime_profiler.take()
            && let Err(error) = profiler.stop_with_diagnostics("drop", Some(diagnostics))
        {
            log_error!("Failed to write runtime profile on shutdown: {error:#}");
        }
    }
}

impl EditorView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self::new_with_mode(cx, false, false, None, true)
    }

    pub(crate) fn new_without_session(cx: &mut Context<Self>) -> Self {
        Self::new_with_mode(cx, false, false, None, false)
    }

    fn new_with_mode(
        cx: &mut Context<Self>,
        embedded_editor: bool,
        embedded_read_only: bool,
        initial_text: Option<&str>,
        restore_session: bool,
    ) -> Self {
        let sidebar_root = PathBuf::new();
        let expanded_dirs = HashSet::new();
        let sidebar_error = None;
        let app_settings = AppSettings::load();
        let runtime_profiler = if embedded_editor {
            None
        } else {
            match profiler::RuntimeProfiler::start_from_env() {
                Ok(profiler) => profiler,
                Err(error) => {
                    log_error!("Failed to start runtime profiler from environment: {error:#}");
                    None
                }
            }
        };
        if !embedded_editor {
            settings_panel::apply_app_icon_to_dock();
            // Resolve the login-shell PATH early so terminal CLI detection
            // works even when the app was launched from Finder.
            chat_panel::prefetch_login_shell_path(cx);
        }
        let ui_language = app_settings.ui_language();
        let mut welcome_tab = builtin_welcome_tab(ui_language);
        welcome_tab.editor_left_aligned = app_settings.default_left_align;
        if let Some(text) = initial_text {
            welcome_tab.set_snapshot_text(text.to_string());
            welcome_tab.snapshot.cursor_offset = text.len();
            welcome_tab.snapshot.cursor_anchor = text.len();
        }
        let welcome_file_kind = welcome_tab.file_kind.clone();
        let buffer = Buffer::from_text(&welcome_tab.snapshot.text);
        // A non-embedded editor immediately restores its session (or opens the
        // launch file) and reparses, so parsing the placeholder document here
        // would be thrown away before the first frame.
        let mut decorations = if embedded_editor {
            markdown::parse_decorations(buffer.text())
        } else {
            Vec::new()
        };
        if embedded_editor {
            fold::decorate_empty_front_matter(&buffer, &mut decorations);
        }
        let theme_kind = app_settings.theme_kind();
        let editor_theme_mode = app_settings.editor_theme_mode_for_appearance(theme_kind.is_dark());
        let theme = crate::theme::apply_editor_theme_mode(
            &theme_kind.build(),
            editor_theme_mode,
            theme_kind.is_dark(),
        );
        let ui_theme = app_settings.ui_theme_for(theme_kind);
        let mut ui_spec = app_settings.ui_style_spec();
        ui_spec.animations_enabled = false;
        let dark_sidebar_theme = app_settings.dark_theme_kind().build();
        let mut styles = crate::style::Styles::from_theme_with_spec_and_sidebar_theme(
            &theme,
            &ui_theme,
            app_settings.sidebar_always_dark,
            &dark_sidebar_theme,
            ui_spec,
        );
        // Keep Markdown headings at their original sizes while rendering body
        // text one point smaller than the configured legacy size.
        styles.editor.editor_font_size_px = app_settings.effective_editor_font_size();
        styles.editor.editor_paragraph_line_height_factor = app_settings.line_height;
        styles.editor.editor_heading_line_height_factor = app_settings.line_height;
        styles.editor.editor_letter_spacing_px = app_settings.letter_spacing;
        styles.editor.editor_max_width_px = app_settings.effective_editor_content_width();
        styles.ui_font_family = crate::platform::fonts::intern_family(&app_settings.ui_font);
        styles.editor.editor_body_latin_font_family =
            crate::platform::fonts::intern_family(&app_settings.body_latin_font);
        styles.editor.editor_body_cjk_font_family =
            crate::platform::fonts::intern_family(&app_settings.body_cjk_font);
        styles.editor.editor_heading_latin_font_family =
            styles.editor.editor_body_latin_font_family;
        styles.editor.editor_heading_cjk_font_family = styles.editor.editor_body_cjk_font_family;
        styles.editor.editor_monospace_font_family =
            crate::platform::fonts::intern_family(&app_settings.code_font);
        if embedded_editor {
            // Panel-embedded editors (agent transcript/composer) use compact
            // chrome: tight padding, full-width wrapping, and a smaller body
            // font tuned for the utility panel.
            styles.editor.editor_font_size_px = 12.0;
            styles.editor.editor_h1_font_size_px = 15.0;
            styles.editor.editor_h2_font_size_px = 14.0;
            styles.editor.editor_h3_font_size_px = 13.0;
            styles.editor.editor_h4_font_size_px = 12.0;
            styles.editor.editor_h5_font_size_px = 12.0;
            styles.editor.editor_h6_font_size_px = 12.0;
            if embedded_read_only {
                styles.editor.editor_padding_left_px = 12.0;
                styles.editor.editor_padding_right_px = 12.0;
                styles.editor.editor_padding_top_px = 10.0;
                styles.editor.editor_padding_bottom_px = 12.0;
            } else {
                // Composer: compact, equal padding on all four sides.
                styles.editor.editor_padding_left_px = 8.0;
                styles.editor.editor_padding_right_px = 8.0;
                styles.editor.editor_padding_top_px = 8.0;
                styles.editor.editor_padding_bottom_px = 8.0;
            }
            styles.editor.editor_max_width_px = 4096.0;
            styles.editor.editor_paragraph_line_height_factor = 1.5;
            styles.editor.editor_heading_line_height_factor = 1.4;
        }
        let init_max_width = styles.editor.editor_max_width_px;
        let init_padding_left = styles.editor.editor_padding_left_px;
        let init_padding_right = styles.editor.editor_padding_right_px;
        let init_cursor_opacity = styles.cursor.cursor_opacity_max;
        let init_scrollbar_opacity = styles.self_drawn.scrollbar.idle_opacity;
        let init_scrollbar_width = styles.self_drawn.scrollbar.width_px;
        let minimap_motion = minimap::MinimapMotion::new(
            app_settings.minimap_position,
            app_settings.minimap_last_side,
        );
        let editor = cx.weak_entity();
        let dialog_key_interceptor = cx.intercept_keystrokes(move |event, window, cx| {
            let Some(editor) = editor.upgrade() else {
                return;
            };
            let editor = editor.read(cx);
            if editor.dialog.is_none()
                || !editor
                    .presentation_window
                    .is_some_and(|handle| handle.window_id() == window.window_handle().window_id())
                || editor.dialog_focus.focused(window).is_none()
            {
                return;
            }
            let key = event.keystroke.key.as_str();
            let modifiers = event.keystroke.modifiers;
            let allowed = (modifiers == gpui::Modifiers::none()
                && matches!(key, "tab" | "enter" | "space" | "escape"))
                || (key == "tab"
                    && modifiers
                        == gpui::Modifiers {
                            shift: true,
                            ..Default::default()
                        });
            if !allowed {
                window.prevent_default();
                cx.stop_propagation();
            }
        });
        let mut this = Self {
            remote_workspace: None,
            parked_remote_workspaces: Vec::new(),
            remote_connect_epoch: 0,
            remote_workspace_active: false,
            live_view: None,
            ssh_restore: None,
            ssh_restore_more: Vec::new(),
            ssh_restore_error: None,
            ssh_restore_errors: HashMap::new(),
            remote_documents: HashMap::new(),
            remote_input: None,
            remote_input_button_focus: [cx.focus_handle(), cx.focus_handle()],
            remote_sidebar_edit: None,
            remote_generation: 0,
            remote_input_generation: 0,
            remote_search_generation: 0,
            remote_watch_generation: 0,
            remote_saves_inflight: HashSet::new(),
            remote_opens_inflight: HashSet::new(),
            buffer,
            cursor: Cursor::new(),
            extra_cursors: Vec::new(),
            window_focus_handle: cx.focus_handle(),
            focus_handle: cx.focus_handle(),
            embedded_editor,
            session_persistence_enabled: !embedded_editor && restore_session,
            embedded_content_height: Cell::new(0.0),
            embedded_stick_to_bottom: true,
            embedded_read_only,
            theme_kind,
            editor_theme_mode,
            theme,
            styles,
            decorations,
            lazy_markdown_decorations: None,
            source_syntax_context: RefCell::new(input_ime::SourceContextCache::default()),
            markdown_outline_index: RefCell::new(None),
            markdown_outline_build_task: None,
            markdown_outline_epoch: 0,
            large_document_frame_bench: None,
            scroll_offset: 0.0,
            minimap_state: minimap::MinimapState::default(),
            minimap_motion,
            minimap_motion_epoch: 0,
            minimap_motion_task: None,
            is_selecting: false,
            vertical_move_goal_x: None,
            last_scroll_cursor_visual_x: None,
            wrap_boundary_affinity: None,
            line_display_info: Vec::new(),
            shaped_text_cache: RefCell::new(element::ShapedTextCache::default()),
            table_layout_cache: RefCell::new(element::TableLayoutCache::default()),
            last_minimap_snapshot_signature: Cell::new(None),
            visible_line_geometry: Vec::new(),
            visible_geometry_viewport: None,
            painted_ime_caret: None,
            occurrence_reveal: None,
            pending_line_display_transfer: None,
            pending_code_fence: None,
            line_display_trim_update_counter: Cell::new(0),
            line_geometry_cache_dirty: Cell::new(true),
            line_geometry_cache: RefCell::new(LineGeometryCacheState::default()),
            indent_guide_step_cache_dirty: Cell::new(true),
            indent_guide_step_cache: Cell::new(4),
            layout_dirty: false,
            pending_scroll_to_cursor: false,
            pending_center_cursor_in_view: false,
            pending_center_cursor_in_view_immediately: false,
            center_cursor_confirm_frames: 0,
            kill_ring: None,
            pending_preview_reveal: None,
            fold_scroll_guard: None,
            pending_typing_scroll_guard: None,
            pending_click_anchor: None,
            document_mode_scroll_anchor: None,
            pending_history_transaction: None,
            code_mode_preview_key: None,
            generated_preview_rerender_task: None,
            generated_preview_rerender_pending: false,
            last_viewport_height: 0.0,
            last_viewport_width: init_max_width,
            cursor_opacity: init_cursor_opacity,
            blink_epoch: 0,
            cursor_blink_allowed: false,
            marked_range: None,
            extra_marked_ranges: Vec::new(),
            ime_composition_snapshot: None,
            fold_ime_cancellation: input_entity::FoldImeCancellation::default(),
            checkbox_areas: Vec::new(),
            front_matter_type_areas: Vec::new(),
            front_matter_text_areas: Vec::new(),
            front_matter_delete_areas: Vec::new(),
            front_matter_list_scroll_areas: Vec::new(),
            front_matter_list_scroll_offsets: HashMap::new(),
            front_matter_group_focus: Vec::new(),
            front_matter_group_geometry_dirty: false,
            front_matter_columns: None,

            hovering_checkbox: false,
            hovering_checkbox_line: None,
            hovering_checkbox_bounds: None,
            image_click_areas: Vec::new(),
            active_image_bounds: None,
            image_preview_zoom_areas: Vec::new(),
            image_preview_fit_width_areas: Vec::new(),
            generated_preview_click_areas: Vec::new(),
            generated_preview_image_areas: Vec::new(),
            generated_preview_zoom_areas: Vec::new(),
            generated_preview_action_areas: Vec::new(),
            preview_overlay_action_areas: Vec::new(),
            hovering_image_preview_line: None,
            hovering_generated_preview_line: None,
            hovering_generated_preview_zoom_line: None,
            hovering_generated_preview_action: None,
            hovering_preview_overlay_action: None,
            generated_preview_actions_visible_line: None,
            generated_preview_actions_opacity: 0.0,
            generated_preview_actions_opacity_target: 0.0,
            generated_preview_actions_opacity_epoch: 0,
            generated_preview_actions_opacity_task: None,
            code_block_hover_areas: Vec::new(),
            code_block_copy_areas: Vec::new(),
            code_block_display_action_areas: Vec::new(),
            hovering_code_block_start: None,
            hovering_code_block_copy_start: None,
            hovering_code_block_display_action: None,
            code_block_horizontal_scrollbars: Vec::new(),
            code_block_horizontal_scrollbar_hovered: None,
            code_block_horizontal_scrollbar_visible_line: None,
            code_block_horizontal_scrollbar_opacity: 0.0,
            code_block_horizontal_scrollbar_opacity_target: 0.0,
            code_block_horizontal_scrollbar_opacity_epoch: 0,
            code_block_horizontal_scrollbar_opacity_task: None,
            code_block_horizontal_scrollbar_thickness: init_scrollbar_width,
            code_block_horizontal_scrollbar_thickness_target: init_scrollbar_width,
            code_block_horizontal_scrollbar_thickness_epoch: 0,
            code_block_horizontal_scrollbar_thickness_task: None,
            code_block_horizontal_scrollbar_drag: None,
            pending_code_block_horizontal_scrollbar_drag_position: None,
            code_block_horizontal_scrollbar_drag_task: None,
            copied_code_block_start: None,
            copied_export: None,
            export_copy_feedback_epoch: 0,
            code_block_copy_feedback_epoch: 0,
            table_click_areas: Vec::new(),
            table_column_border_segments: Vec::new(),
            table_row_border_segments: Vec::new(),
            table_boundary_caret_areas: Vec::new(),
            table_cursor_paint_bounds: None,
            table_cell_selection: None,
            table_boundary_caret: None,
            table_boundary_drag_origin: None,
            table_drag: None,
            hovering_table_start: None,
            hovering_handle: None,
            table_handles: table_handles::TableHandles::default(),
            table_border_segment_areas: Vec::new(),
            table_source: None,
            table_size_hover: None,
            selected_handle: None,
            image_cache: HashMap::new(),
            pdf_views: HashMap::new(),
            pdf_search_counts: HashMap::new(),
            retired_images: Vec::new(),
            generated_preview_svg_cache: HashMap::new(),
            mermaid_preview_worker: Default::default(),
            generated_preview_overlay_cache: HashMap::new(),
            generated_preview_views: HashMap::new(),
            generated_preview_drag_state: None,
            sidebar_root: sidebar_root.clone(),
            expanded_dirs,
            selected_sidebar_paths: HashSet::new(),
            current_file_path: None,
            sidebar_error,
            tabs: vec![welcome_tab],
            tab_layout_cache: HashMap::new(),
            tab_generated_preview_cache: HashMap::new(),
            active_tab_id: Some(WELCOME_TAB_ID.to_string()),
            active_tab_index_cache: Cell::new(Some(0)),
            active_file_kind_cache: welcome_file_kind,
            next_tab_id: 1,
            preview_open_epoch: 0,
            panes: vec![Pane::new(0)],
            pane_layout: PaneLayout::Leaf(0),
            focused_pane_id: 0,
            swapped_pane_id: None,
            next_pane_id: 1,
            pane_bounds: HashMap::new(),
            pane_editor_content_views: HashMap::new(),
            pane_caret_overlay_views: HashMap::new(),
            selection_toolbar_menu_hover: menus::SelectionToolbarMenuHover::default(),
            table_adjustment_menu: menus::TableAdjustmentMenu::default(),
            line_format_toolbar_geometries: Vec::new(),
            line_drag: None,
            line_drag_scroll_task: None,
            line_drop_flash: None,
            line_drop_flash_task: None,
            format_line_areas: Vec::new(),
            format_trigger_areas: Vec::new(),
            hovering_format_line: None,
            hovering_format_trigger_line: None,
            format_trigger_line: None,
            line_format_toolbar_line: None,
            line_format_toolbar_bounds: None,
            line_format_toolbar_pinned_origin: None,
            inline_format_toolbar_geometry: None,
            inline_format_toolbar_bounds: None,
            inline_format_toolbar_pinned_origin: None,
            inline_format_toolbar_menu_open: false,
            inline_format_toolbar_dismissed_selection: None,
            line_format_toolbar_hovered: false,
            line_format_toolbar_opacity: 0.0,
            line_format_toolbar_opacity_target: 0.0,
            line_format_toolbar_animation_epoch: 0,
            line_format_toolbar_animation_task: None,
            format_trigger_opacity: 0.0,
            format_trigger_opacity_target: 0.0,
            format_trigger_animation_epoch: 0,
            format_trigger_animation_task: None,
            tab_drag_split_target: None,
            context_menu_pane_target: None,
            pane_resize_drag: None,
            last_editor_left: 0.0,
            last_editor_width: init_max_width,
            last_content_left: init_padding_left,
            last_text_width: init_max_width - init_padding_left - init_padding_right,
            last_window_scale_factor: 1.0,
            content_origin: Point::default(),
            last_stable_input_bounds: None,
            pending_input_bounds: None,
            preview_overlay: None,
            preview_overlay_press: None,
            preview_overlay_bounds: None,
            preview_overlay_image_bounds: None,
            last_mouse_down_target: None,
            selection_drag_has_moved: false,
            context_menu: None,
            context_menu_focus: crate::ui::interaction::FocusScope::new(vec![cx.focus_handle()]),
            preview_overlay_focus: crate::ui::interaction::FocusScope::new(vec![cx.focus_handle()]),
            quick_open_previous_focus: None,
            language_picker_previous_focus: None,
            context_menu_key_subscription: None,
            workspace_menu_selected: None,
            generic_menu: menus::GenericMenuState::default(),
            format_toolbar_menu_origin: None,
            workspace_menu_action_selected: None,
            workspace_menu_scroll: ScrollHandle::new(),
            resource_menu_selected: None,
            tab_menu_selected: None,
            resource_export_selected: None,
            resource_export_scroll: ScrollHandle::new(),
            suppress_next_editor_mouse_up: false,
            context_submenu: None,
            context_submenu_aim: None,
            context_submenu_hovered: false,
            format_context_menu_bounds: Rc::new(Cell::new(None)),
            format_heading_trigger_bounds: Rc::new(Cell::new(None)),
            format_more_trigger_bounds: Rc::new(Cell::new(None)),
            export_trigger_bounds: Rc::new(Cell::new(None)),
            context_menu_opacity: 0.0,
            context_menu_opacity_target: 0.0,
            context_menu_opacity_epoch: 0,
            context_menu_opacity_task: None,
            sidebar_edit: None,
            sidebar_edit_blur_sub: None,
            file_clipboard: None,
            resource_clipboard: None,
            chat_resource_snapshots: Vec::new(),
            multi_cursor_clipboard: None,
            ui_scale: app_settings.ui_scale,
            #[cfg(target_os = "macos")]
            traffic_light_ui_scale: None,
            #[cfg(not(target_os = "macos"))]
            window_is_maximized: false,
            #[cfg(target_os = "linux")]
            client_side_window_decorations: false,
            folded_sections: HashSet::new(),
            folded_section_ends: HashMap::new(),
            folded_image_previews: HashSet::new(),
            fit_width_image_previews: HashSet::new(),
            generated_preview_keys: HashSet::new(),
            gutter_fold_areas: Vec::new(),
            code_block_fold_hover_areas: Vec::new(),
            line_diff: line_diff::TextLineDiff::default(),
            line_diff_comparison: None,
            line_diff_selection: None,
            line_diff_reveal_started: None,
            line_diff_reveal_progress: 1.0,
            line_diff_reveal_from: 0.0,
            line_diff_reveal_target: 1.0,
            line_diff_selection_dragging: false,
            line_diff_selection_layouts: Vec::new(),
            line_diff_areas: Vec::new(),
            line_diff_restore_areas: Vec::new(),
            line_diff_hovered_hunk: None,
            line_diff_preview_visual_rows: std::cell::RefCell::new(HashMap::new()),
            line_diff_preview_data: std::cell::RefCell::new(HashMap::new()),
            line_diff_tab_id: None,
            line_diff_dirty: true,
            image_edit_areas: Vec::new(),
            hovering_image_edit_line: None,
            hovering_fold_line: None,
            hovering_gutter_fold_area: false,
            gutter_fold_reveal: 0.0,
            gutter_fold_reveal_target: 0.0,
            gutter_fold_reveal_epoch: 0,
            gutter_fold_reveal_task: None,
            image_drag_state: None,
            command_held: false,
            hovered_editor_position: None,
            editor_scrollbar_hovered: false,
            editor_scrollbar_revealed: false,
            editor_scrollbar_opacity: init_scrollbar_opacity,
            editor_scrollbar_opacity_target: init_scrollbar_opacity,
            editor_scrollbar_opacity_epoch: 0,
            editor_scrollbar_opacity_task: None,
            editor_scrollbar_width: init_scrollbar_width,
            editor_scrollbar_width_target: init_scrollbar_width,
            editor_scrollbar_width_epoch: 0,
            editor_scrollbar_width_task: None,
            editor_scrollbar_idle_epoch: 0,
            editor_scrollbar_idle_task: None,
            editor_scrollbar_drag: None,
            pending_editor_scrollbar_drag_position: None,
            editor_scrollbar_drag_task: None,
            panel_scrollbars: PanelScrollbarKind::ALL
                .into_iter()
                .map(|kind| {
                    (
                        kind,
                        PanelScrollbarState::new(init_scrollbar_opacity, init_scrollbar_width),
                    )
                })
                .collect(),
            sidebar_custom_width: None,
            last_typing_checkpoint_time: None,
            last_typing_checkpoint_offset: None,
            sidebar_resizing: false,
            sidebar_display_width: 0.0,
            sidebar_layout_width: 0.0,
            sidebar_width_target: 0.0,
            sidebar_width_epoch: 0,
            sidebar_width_task: None,
            heading_submenu_open: false,
            menu_selected_index: 0,
            slash_menu_start: None,
            slash_menu_anchor: None,
            slash_filter: String::new(),
            wiki_link_start: None,
            wiki_link_query: String::new(),
            wiki_link_recent_results: Vec::new(),
            wiki_link_search_results: Vec::new(),
            remote_wiki_link_results: Vec::new(),
            wiki_link_recent_task: None,
            wiki_link_search_task: None,
            sidebar_visible: false,
            editor_left_aligned: app_settings.default_left_align,
            reading_mode: false,
            source_mode: false,
            source_word_wrap: true,
            indent_settings: IndentSettings::default(),
            tab_drag_candidate_id: None,
            tab_drag_press_position: None,
            tab_dragging_id: None,
            recently_closed_tabs: Vec::new(),
            tab_navigation_history: vec![TabNavigationTarget::LiveTab(WELCOME_TAB_ID.to_string())],
            tab_navigation_index: 0,
            tab_navigation_suspended: false,
            dialog: None,
            dialog_focus: crate::ui::interaction::FocusScope::new(vec![
                cx.focus_handle(),
                cx.focus_handle(),
                cx.focus_handle(),
            ]),
            _dialog_key_interceptor: dialog_key_interceptor,
            notifications: Vec::new(),
            next_notification_id: 0,
            session_restore: Default::default(),
            pending_close_tab_ids: Vec::new(),
            close_tab_return_to: None,
            focused_sidebar_path: None,
            suppress_next_sidebar_sync_path: None,
            sidebar_selection_anchor: None,
            sidebar_sort_mode: app_settings.sidebar_sort_mode(),
            file_list_display_mode: app_settings.file_list_display_mode(),
            sidebar_starred_collapsed: false,
            sidebar_starred_scroll_handle: ScrollHandle::new(),
            focused_starred_path: None,
            sidebar_drag_hover_target: None,
            sidebar_drag_expand_hover_dir: None,
            remote_drag_expand_hover_dir: None,
            sidebar_drag_child_hover_position: None,
            sidebar_drag_scroll_task: None,
            selection_drag_scroll_task: None,
            selection_drag_position: None,
            suppress_fold_for_empty_selection_drag: false,
            sidebar_drag_expand_task: None,
            remote_drag_expand_task: None,
            sidebar_drag_auto_expanded_dirs: HashSet::new(),
            remote_drag_auto_expanded_dirs: HashSet::new(),
            sidebar_items_cache: Rc::new(Vec::new()),
            sidebar_filter: sidebar_filter::SidebarFilter::default(),
            sidebar_motion_view: None,
            sidebar_tree_motion: None,
            sidebar_starred_motion: None,
            sidebar_guide_cache: None,
            sidebar_items_dirty: true,
            sidebar_directory_children: HashMap::new(),
            sidebar_directory_loading: HashSet::new(),
            sidebar_dir_file_counts: HashMap::new(),
            sidebar_dir_file_counts_loading: HashSet::new(),
            sidebar_dir_file_counts_dirty: HashSet::new(),
            sidebar_directory_epoch: 0,
            sidebar_directory_refresh_pending: false,
            sidebar_scroll_handle: ScrollHandle::new(),
            pending_sidebar_scroll_top: Rc::new(Cell::new(None)),
            pending_sidebar_scroll_anchor: None,
            pending_sidebar_reveal_path: None,
            tab_bar_scroll_handle: ScrollHandle::new(),
            file_list_dir: PathBuf::new(),
            file_list_items: Vec::new(),
            file_list_dirty: true,
            file_list_loaded_dir: None,
            file_list_epoch: 0,
            file_list_task: None,
            file_list_detail_task: None,
            file_list_images: HashMap::new(),
            file_list_link_index: Arc::default(),
            file_list_scroll_handle: ScrollHandle::new(),
            pending_file_list_scroll_top: Rc::new(Cell::new(None)),
            file_list_custom_width: app_settings.file_list_width,
            file_list_visible: app_settings.file_list_visible,
            file_list_display_width: 0.0,
            file_list_layout_width: 0.0,
            file_list_width_target: 0.0,
            file_list_width_epoch: 0,
            file_list_width_task: None,
            file_list_resizing: false,
            file_list_resize_grab_offset_x: 0.0,
            file_list_pending_reveal_path: None,
            file_list_pending_reveal_centered: false,
            sidebar_edit_in_file_list: false,
            file_list_menu_origin: false,
            workspaces: Vec::new(),
            workspace_states: HashMap::new(),
            swapped_workspace_root: None,
            focused_workspace_root: None,
            workspace_roots_scroll: ScrollHandle::new(),
            workspace_strip_scroll: ScrollHandle::new(),
            workspace_strip_order: Vec::new(),
            workspace_strip_drop_target: None,
            workspace_drop_target: None,
            workspace_drag_scroll: None,
            workspace_close: None,
            pending_remote_expanded: HashMap::new(),
            last_save_directory: None,
            last_remote_save_directories: std::collections::BTreeMap::new(),
            _watcher_task: None,
            temp_save_tasks: HashMap::new(),
            temp_save_epochs: HashMap::new(),
            auto_save_tasks: HashMap::new(),
            auto_save_epochs: HashMap::new(),
            outline_rail_visible: app_settings.outline_rail_visible,
            outline_rail_hovered: false,
            outline_rail_clicked_active_line: None,
            outline_rail_collapsed_heading_lines: HashSet::new(),
            outline_tab_states: HashMap::new(),
            outline_headings_cache: RefCell::new(Vec::new()),
            outline_headings_cache_dirty: Cell::new(true),
            outline_panel_layout_epoch: 0,
            outline_panel_layout_cache: RefCell::new(outline::OutlinePanelLayoutCache::default()),
            outline_fold_motion: RefCell::new(None),
            outline_rail_previous_active_line: Cell::new(None),
            outline_rail_last_active_line: Cell::new(None),
            outline_rail_active_since: Cell::new(None),
            outline_rail_hover_from: Cell::new(0.0),
            outline_rail_hover_target: Cell::new(0.0),
            outline_rail_hover_since: Cell::new(None),
            outline_rail_zone_from_right: Cell::new(0.0),
            info_panel_scroll_handle: ScrollHandle::new(),
            info_panel_export_height: Rc::new(Cell::new(None)),
            outline_panel_scroll_handle: ScrollHandle::new(),
            info_panel_cache_tab_id: None,
            info_panel_cache_result: None,
            info_panel_refresh_epoch: 0,
            info_panel_refresh_task: None,
            utility_panel: None,
            displayed_utility_panel: None,
            info_panel_custom_width: None,
            outline_panel_custom_width: None,
            utility_panel_resizing: false,
            utility_panel_display_width: 0.0,
            utility_panel_layout_width: 0.0,
            utility_panel_width_target: 0.0,
            utility_panel_width_epoch: 0,
            utility_panel_width_task: None,
            theme_debugger_visible: false,
            displayed_theme_debugger: false,
            theme_debugger_display_width: 0.0,
            theme_debugger_width_target: 0.0,
            theme_debugger_width_epoch: 0,
            theme_debugger_width_task: None,
            theme_debugger_scroll_handle: ScrollHandle::new(),
            theme_debugger_section: theme_debugger::ThemeDebuggerSection::Interface,
            theme_debugger_selected_field: ThemeColorField::TextPrimary,
            theme_debugger_hex_editor: None,
            theme_debugger_alpha_editor: None,
            theme_debugger_drag_target: None,
            theme_debugger_sv_bounds: std::rc::Rc::new(std::cell::Cell::new(None)),
            theme_debugger_hue_bounds: std::rc::Rc::new(std::cell::Cell::new(None)),
            theme_debugger_alpha_bounds: std::rc::Rc::new(std::cell::Cell::new(None)),
            scroll_anim_epoch: 0,
            outline_navigation_epoch: None,
            toolbar_hidden_by_scroll: false,
            toolbar_corner_hovered: false,
            toolbar_opacity: 1.0,
            toolbar_opacity_target: 1.0,
            toolbar_opacity_epoch: 0,
            toolbar_opacity_task: None,
            toolbar_hide_task: None,
            toolbar_corner_hide_task: None,
            last_window_width: 1360.0,
            last_window_height: 820.0,

            search_visible: false,
            search_query: String::new(),
            search_replace: String::new(),
            search_replace_visible: false,
            search_case_sensitive: false,
            search_whole_word: false,
            search_use_regex: false,
            search_matches: Vec::new(),
            search_current_index: None,
            search_scan_complete: true,
            search_scan_epoch: 0,
            search_scan_buffer_len: 0,
            search_scan_task: None,
            search_query_editor: None,
            search_replace_editor: None,
            pending_editor_focus: false,

            workspace_search_visible: false,
            workspace_search_disclosure: RefCell::new(None),
            workspace_search_display_width: 0.0,
            workspace_search_layout_width: 0.0,
            workspace_search_width_target: 0.0,
            workspace_search_width_epoch: 0,
            workspace_search_width_task: None,
            workspace_search_query: String::new(),
            workspace_search_case_sensitive: false,
            workspace_search_whole_word: false,
            workspace_search_use_regex: false,
            workspace_search_filters_visible: false,
            workspace_search_include: String::new(),
            workspace_search_exclude: String::new(),
            workspace_search_include_editor: None,
            workspace_search_exclude_editor: None,
            workspace_search_filter_error: false,
            workspace_search_collapse_all: false,
            workspace_search_collapse_toggled: HashSet::new(),
            workspace_search_results: Vec::new(),
            workspace_search_staging_results: Vec::new(),
            workspace_search_selected_match: None,
            workspace_search_pending_navigation: None,
            workspace_search_highlight_path: None,
            workspace_search_highlight_ranges: Vec::new(),
            workspace_search_highlight_current_index: None,
            outline_flash_highlight_path: None,
            outline_flash_highlight_ranges: Vec::new(),
            outline_flash_highlight_current_index: None,
            outline_flash_epoch: 0,
            workspace_search_editor: None,
            workspace_search_focus_sub: None,
            workspace_search_blur_sub: None,
            workspace_search_input_focused: false,
            workspace_search_task: None,
            workspace_search_epoch: 0,
            workspace_search_pending_paths: Vec::new(),
            workspace_search_has_more: false,
            workspace_search_remote: None,
            remote_pending_search_match: None,
            workspace_search_scroll_handle: ScrollHandle::new(),
            workspace_search_render_limit: list_viewport::SEARCH_LIST_POLICY.initial_count,
            workspace_search_resizing: false,
            workspace_search_index: None,
            workspace_search_index_task: None,
            workspace_search_index_epoch: 0,
            workspace_search_index_dirty_paths: HashSet::new(),

            quick_open_visible: false,
            quick_open_query: String::new(),
            quick_open_results: Vec::new(),
            remote_quick_open_results: Vec::new(),
            remote_sidebar_filter_rows: Vec::new(),
            remote_sidebar_filter_collapsed: HashSet::new(),
            remote_sidebar_filter_task: None,
            remote_sidebar_filter_epoch: 0,
            quick_open_selected_index: 0,
            quick_open_editor: None,
            quick_open_task: None,
            quick_open_epoch: 0,
            quick_open_index_root: None,
            quick_open_file_index: Vec::new(),
            quick_open_scroll_handle: ScrollHandle::new(),
            quick_open_render_limit: list_viewport::SEARCH_LIST_POLICY.initial_count,
            command_palette_visible: false,
            command_palette_query: String::new(),
            command_palette_selected_index: 0,
            command_palette_editor: None,
            command_palette_scroll_handle: ScrollHandle::new(),
            command_palette_pending: None,
            command_origin: None,
            command_focus_is_text_input: false,
            #[cfg(target_os = "linux")]
            application_menu: None,
            #[cfg(target_os = "linux")]
            application_menu_alt_pending: false,
            #[cfg(target_os = "linux")]
            application_menu_alt_down: false,
            #[cfg(target_os = "linux")]
            clear_menu_origin_after_dispatch: false,
            pending_command_focus_restore: false,
            command_palette_pane_mode: false,
            command_palette_workspace_mode: false,
            command_palette_pending_pane: None,
            language_picker_visible: false,
            language_picker_mode: language_picker::LanguagePickerMode::Language,
            language_picker_anchor: None,
            status_bar_indent_button_bounds: Rc::new(Cell::new(None)),
            status_bar_language_button_bounds: Rc::new(Cell::new(None)),
            language_picker_query: String::new(),
            language_picker_items: Vec::new(),
            language_picker_selected_index: 0,
            language_picker_scroll_handle: ScrollHandle::new(),
            language_picker_editor: None,
            terminal_tab_states: HashMap::new(),
            terminal_focus_history: Vec::new(),
            pending_terminal_focus: None,
            pending_terminal_inputs: HashMap::new(),
            chat_terminal_cell_width_px: 0.0,
            chat_terminal_cell_height_px: 0.0,
            code_block_display_overrides: HashMap::new(),
            non_markdown_horizontal_scroll_states: HashMap::new(),

            // Settings panel state
            settings_scroll_handle: ScrollHandle::new(),
            settings_header_scroll_handle: ScrollHandle::new(),
            settings_variables_scroll_handle: ScrollHandle::new(),
            pending_settings_section: Rc::new(Cell::new(None)),
            settings_theme_dark_mode: theme_kind.is_dark(),
            settings_font_picker: None,
            settings_font_picker_editor: None,
            settings_font_size_editor: None,
            settings_ui_font_size_editor: None,
            settings_line_height_editor: None,
            settings_letter_spacing_editor: None,
            settings_editor_content_width_editor: None,
            settings_stepper_blur_subscriptions: Vec::new(),
            settings_attachment_folder_editor: None,
            settings_terminal_command_args_editor: None,
            settings_terminal_font_size_editor: None,
            font_picker_trigger_position: None,
            font_picker_button_bounds: std::collections::HashMap::new(),
            cached_font_names: None,
            update_state: UpdateState::Idle,
            update_task: None,
            update_poll_task: None,
            update_check_is_manual: false,
            system_appearance: None,
            window_is_fullscreen: false,
            #[cfg(any(windows, test))]
            last_native_window_title: None,
            ui_language,
            app_settings,
            motion_overlays: Default::default(),
            panel_views: Default::default(),
            presentation_window: None,
            theme_color_transition_pending: false,
            system_reduced_motion: None,
            motion_window_active: false,
            system_motion_task: None,
            runtime_profiler,
            runtime_profile_mouse_move_events: 0,
            runtime_profile_render_frames: 0,
        };
        this.last_content_left = this.padding_left();
        this.last_text_width =
            (init_max_width - this.padding_left() - this.padding_right()).max(this.scaled(120.0));
        if !embedded_editor {
            session_store::initialize_session_runtime(cx);
            if restore_session {
                session_store::restore_session(&mut this, cx);
            }
            let workspace = this.active_starred_workspace_key();
            if this.app_settings.migrate_legacy_stars(&workspace) {
                this.save_settings_in_background(cx);
            }
            this.sidebar_starred_collapsed = this
                .app_settings
                .stars_for(&workspace)
                .is_some_and(|stars| stars.collapsed);
            if this.decorations.is_empty() {
                this.reparse();
            }
            this.refresh_builtin_tab_titles();
            this.sync_panel_display_state();
            this.start_update_polling(cx);
        } else {
            this.editor_left_aligned = true;
            this.cursor.offset = this.buffer.len();
            this.cursor.anchor = this.buffer.len();
        }
        this.start_blinking(cx);
        if !embedded_editor {
            this.start_watching(cx);
        }
        if !embedded_editor {
            this.ensure_font_size_editor(cx);
            this.ensure_ui_font_size_editor(cx);
        }
        this.toolbar_opacity = this.desired_toolbar_opacity();
        this.toolbar_opacity_target = this.toolbar_opacity;
        // Warm up the syntect syntax set off the UI thread so the first code
        // block render doesn't pay the grammar-loading cost.
        if !embedded_editor {
            cx.background_executor()
                .spawn(async {
                    let _ = helpers::syntax_set();
                })
                .detach();
            let (_, keybinding_warnings) =
                shortcut::keybinding_overrides(&this.app_settings.keybindings);
            for warning in keybinding_warnings {
                let message = format!("{}: {warning}", this.t(TextKey::OperationFailed));
                this.notify_error(message, cx);
            }
        }

        this
    }

    pub(crate) fn t(&self, key: TextKey) -> &'static str {
        crate::i18n::translate(self.ui_language, key)
    }

    pub(crate) fn message(&self, key: crate::i18n::MessageKey) -> &'static str {
        key.text(self.ui_language)
    }

    /// Global icon tooltips are hidden while any menu-like overlay is open.
    pub(crate) fn global_tooltips_suppressed(&self) -> bool {
        self.context_menu.is_some() || self.line_drag.is_some()
    }

    pub(crate) fn refresh_builtin_tab_titles(&mut self) {
        let welcome_title = self.t(TextKey::WelcomeTitle).to_string();
        let settings_title = self.t(TextKey::SettingsTitle).to_string();
        for tab in self.all_tabs_mut() {
            if tab.kind == TabKind::Settings {
                tab.title = settings_title.clone();
            } else if tab.id == WELCOME_TAB_ID && tab.path.is_none() {
                tab.title = welcome_title.clone();
            }
        }
    }

    pub(crate) fn refresh_welcome_tab_content(&mut self, cx: &mut Context<Self>) {
        let text = default_document_text(self.ui_language);
        let first_line_end = text.find('\n').unwrap_or(text.len());
        let active_welcome = self
            .active_tab_index()
            .and_then(|index| self.tabs.get(index))
            .is_some_and(|tab| tab.id == WELCOME_TAB_ID && tab.path.is_none());

        for tab in self.all_tabs_mut() {
            if tab.id == WELCOME_TAB_ID && tab.path.is_none() {
                tab.set_snapshot_text(text.clone());
                tab.snapshot.cursor_offset = first_line_end;
                tab.snapshot.cursor_anchor = first_line_end;
                tab.snapshot.scroll_offset = 0.0;
                tab.snapshot.extra_cursors.clear();
                tab.is_dirty = false;
            }
        }

        if active_welcome {
            self.buffer = Buffer::from_text(&text);
            self.cursor.move_to(first_line_end, &self.buffer);
            self.extra_cursors.clear();
            self.scroll_offset = 0.0;
            self.reparse();
        }
        session_store::persist_session(self);
        cx.notify();
    }

    fn refresh_localized_inputs(&self, cx: &mut Context<Self>) {
        for (input, placeholder) in [
            (
                &self.search_query_editor,
                self.t(TextKey::SearchPlaceholder),
            ),
            (
                &self.search_replace_editor,
                self.t(TextKey::ReplacePlaceholder),
            ),
            (
                &self.workspace_search_editor,
                self.t(TextKey::WorkspaceSearchPlaceholder),
            ),
            (
                &self.quick_open_editor,
                self.t(TextKey::QuickOpenPlaceholder),
            ),
            (
                &self.command_palette_editor,
                self.t(TextKey::CommandPalettePlaceholder),
            ),
            (
                &self.workspace_search_include_editor,
                crate::i18n::search_option_label(self.ui_language, "include_placeholder"),
            ),
            (
                &self.workspace_search_exclude_editor,
                crate::i18n::search_option_label(self.ui_language, "exclude_placeholder"),
            ),
        ] {
            if let Some(input) = input {
                input.update(cx, |input, cx| {
                    if input.placeholder.as_ref() != placeholder {
                        input.placeholder = placeholder.into();
                        cx.notify();
                    }
                });
            }
        }
        self.sync_sidebar_filter_input(cx);
    }

    pub(crate) fn apply_ui_language(&mut self, language: UiLanguage, cx: &mut Context<Self>) {
        if self.ui_language == language {
            self.close_font_picker(cx);
            return;
        }
        self.ui_language = language;
        self.refresh_localized_inputs(cx);
        self.app_settings.language = language.code().to_string();
        self.refresh_builtin_tab_titles();
        self.refresh_welcome_tab_content(cx);
        shortcut::apply_application_menus(cx, shortcut::app_menus(language), language);
        self.invalidate_generated_block_preview_render_caches();
        cx.set_dock_menu(shortcut::dock_menu(language));
        self.finalize_settings_change(cx);
    }

    pub(crate) fn should_show_editor_toolbar(&self, base_visible: bool) -> bool {
        base_visible
            && (self.scroll_offset <= 0.5
                || !self.toolbar_hidden_by_scroll
                || self.toolbar_corner_hovered
                || self.outline_rail_hovered)
    }

    fn toolbar_base_visible(&self) -> bool {
        !self.app_settings.simple_mode
            && !self.tabs.is_empty()
            && !self.active_tab_is_settings()
            && !self.active_tab_is_binary()
            && !self.active_tab_is_terminal()
    }

    fn desired_toolbar_opacity(&self) -> f32 {
        if self.should_show_editor_toolbar(self.toolbar_base_visible()) {
            1.0
        } else {
            self.styles.toolbar.toolbar_hidden_opacity
        }
    }

    pub(crate) fn sync_toolbar_opacity(&mut self, cx: &mut Context<Self>) {
        let target = self.desired_toolbar_opacity();
        if !self.animations_enabled() {
            if self.toolbar_opacity != target {
                cx.notify();
            }
            self.toolbar_opacity_epoch = self.toolbar_opacity_epoch.wrapping_add(1);
            self.toolbar_opacity_task = None;
            self.toolbar_opacity = target;
            self.toolbar_opacity_target = target;
            return;
        }
        if (self.toolbar_opacity_target - target).abs() <= 0.001 {
            return;
        }

        self.toolbar_opacity_target = target;
        self.toolbar_opacity_epoch += 1;
        let epoch = self.toolbar_opacity_epoch;
        let duration_ms = self.styles.toolbar.toolbar_opacity_animation_ms.max(1);
        let step = (16.0 / duration_ms as f32).clamp(0.08, 1.0);

        self.toolbar_opacity_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let done = this
                    .update(cx, |this, cx| {
                        if this.toolbar_opacity_epoch != epoch {
                            return true;
                        }

                        let diff = this.toolbar_opacity_target - this.toolbar_opacity;
                        if diff.abs() <= 0.01 {
                            this.toolbar_opacity = this.toolbar_opacity_target;
                            this.toolbar_opacity_task = None;
                            cx.notify();
                            return true;
                        }

                        this.toolbar_opacity += diff * step;
                        cx.notify();
                        false
                    })
                    .unwrap_or(true);

                if done {
                    return;
                }

                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
            }
        }));
    }

    /// Updates toolbar visibility in response to a scroll change. Crossing away
    /// from the top immediately starts the opacity animation; returning to the
    /// top immediately starts the reveal animation.
    pub(crate) fn update_toolbar_visibility_for_scroll(&mut self, cx: &mut Context<Self>) {
        if self.scroll_offset <= 0.5 {
            self.toolbar_hide_task = None;
            if self.toolbar_hidden_by_scroll {
                self.toolbar_hidden_by_scroll = false;
                self.sync_toolbar_opacity(cx);
            }
            return;
        }

        self.toolbar_hide_task = None;
        let visibility_changed = !self.toolbar_hidden_by_scroll || self.toolbar_corner_hovered;
        self.toolbar_hidden_by_scroll = true;
        self.toolbar_corner_hovered = false;
        if visibility_changed {
            self.sync_toolbar_opacity(cx);
            cx.notify();
        }
    }

    fn editor_scrollbar_can_show(&self) -> bool {
        !self.active_tab_is_image()
            && !self.active_tab_is_binary()
            && !self.active_tab_is_terminal()
            && self.editor_scrollbar_max_scroll() > 1.0
    }

    pub(super) fn rounded_scrollbar_corner_margin(&self) -> f32 {
        match self.styles.ui.spec.appearance.corners {
            crate::style::UiCorners::Square => 0.0,
            crate::style::UiCorners::Half => self.scaled(5.0),
            crate::style::UiCorners::Full => self.scaled(7.0),
        }
    }

    fn editor_scrollbar_corner_margin(&self) -> f32 {
        let pane_width = self.pane_bounds.get(&self.focused_pane_id).map_or_else(
            || (self.last_window_width - self.sidebar_width() - self.right_panel_width()).max(1.0),
            |bounds| f32::from(bounds.size.width),
        );
        if self.minimap_width(pane_width) > 0.0 && !self.minimap_display_is_left() {
            0.0
        } else {
            self.rounded_scrollbar_corner_margin()
        }
    }

    fn editor_scrollbar_track_top(&self) -> f32 {
        self.scaled(self.styles.self_drawn.scrollbar.top_margin_px)
            + self.editor_scrollbar_corner_margin()
    }

    fn editor_scrollbar_track_bottom_margin(&self) -> f32 {
        self.scaled(self.styles.self_drawn.scrollbar.bottom_margin_px)
            + self.editor_scrollbar_corner_margin()
    }

    fn editor_scrollbar_track_height(&self) -> f32 {
        (self.last_viewport_height.max(1.0)
            - self.editor_scrollbar_track_top()
            - self.editor_scrollbar_track_bottom_margin())
        .max(1.0)
    }

    fn editor_scrollbar_hit_width(&self) -> f32 {
        crate::ui::self_drawn::ScrollbarControl::new(
            self.styles.self_drawn.scrollbar,
            self.scaled(1.0),
        )
        .hit_width()
    }

    fn desired_editor_scrollbar_width(&self) -> f32 {
        crate::ui::self_drawn::ScrollbarControl::new(self.styles.self_drawn.scrollbar, 1.0)
            .width(self.editor_scrollbar_hovered || self.editor_scrollbar_drag.is_some())
    }

    pub(crate) fn editor_scrollbar_region_contains(&self, position: Point<Pixels>) -> bool {
        if !self.editor_scrollbar_can_show() {
            return false;
        }

        let left = f32::from(self.content_origin.x);
        let top = f32::from(self.content_origin.y);
        let right = left + self.last_viewport_width.max(1.0);
        let bottom =
            top + self.last_viewport_height.max(1.0) - self.editor_scrollbar_track_bottom_margin();
        let x = f32::from(position.x);
        let y = f32::from(position.y);
        let hit_width = self.editor_scrollbar_hit_width();
        let right_margin = self.scaled(self.styles.self_drawn.scrollbar.right_margin_px);
        let track_top = top + self.editor_scrollbar_track_top();
        x >= right - right_margin - hit_width && x <= right && y >= track_top && y <= bottom
    }

    pub(crate) fn editor_scrollbar_thumb_geometry(&self) -> Option<(f32, f32)> {
        if !self.editor_scrollbar_can_show() {
            return None;
        }

        let track_top = self.editor_scrollbar_track_top();
        let viewport_height = self.editor_scrollbar_track_height();
        let total_content_height = if self.embedded_editor {
            self.total_content_height()
                .max(self.embedded_content_height.get())
        } else {
            self.total_content_height()
        }
        .max(1.0);
        let max_scroll = self.editor_scrollbar_max_scroll();
        if max_scroll <= 0.0 {
            return None;
        }
        let (offset, thumb_height, _) = crate::ui::self_drawn::ScrollbarControl::new(
            self.styles.self_drawn.scrollbar,
            self.scaled(1.0),
        )
        .thumb_geometry(
            viewport_height,
            viewport_height,
            total_content_height,
            self.scroll_offset,
            max_scroll,
            false,
        );
        let thumb_top = track_top + offset;
        Some((thumb_top, thumb_height))
    }

    fn editor_scrollbar_max_scroll(&self) -> f32 {
        // Single source of truth shared with `clamp_scroll`, so the thumb
        // range always matches the actual scrollable range.
        self.max_scroll_offset()
    }

    fn desired_editor_scrollbar_opacity(&self) -> f32 {
        if !self.editor_scrollbar_can_show() {
            0.0
        } else if self.editor_scrollbar_hovered || self.editor_scrollbar_drag.is_some() {
            self.styles.self_drawn.scrollbar.hover_opacity
        } else if self.editor_scrollbar_revealed || self.minimap_state.is_dragging() {
            self.styles.self_drawn.scrollbar.opacity
        } else {
            self.styles.self_drawn.scrollbar.idle_opacity
        }
    }

    fn sync_editor_scrollbar_opacity(&mut self, cx: &mut Context<Self>) {
        let target = self.desired_editor_scrollbar_opacity();
        if !self.animations_enabled() {
            if self.editor_scrollbar_opacity != target {
                cx.notify();
            }
            self.editor_scrollbar_opacity_epoch =
                self.editor_scrollbar_opacity_epoch.wrapping_add(1);
            self.editor_scrollbar_opacity_task = None;
            self.editor_scrollbar_opacity = target;
            self.editor_scrollbar_opacity_target = target;
            return;
        }

        if (self.editor_scrollbar_opacity_target - target).abs() > 0.001 {
            self.editor_scrollbar_opacity_target = target;
        } else if self.editor_scrollbar_opacity_task.is_some()
            || (self.editor_scrollbar_opacity - target).abs() <= 0.01
        {
            return;
        }

        self.editor_scrollbar_opacity_epoch += 1;
        let epoch = self.editor_scrollbar_opacity_epoch;
        let duration_ms = self.styles.self_drawn.scrollbar.fade_animation_ms.max(1);
        let frame_ms = self.styles.self_drawn.scrollbar.animation_frame_ms.max(1);
        let step = (frame_ms as f32 / duration_ms as f32).clamp(0.08, 1.0);

        let pane_id = self.current_pane_id();
        self.editor_scrollbar_opacity_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let done = this
                    .update(cx, |this, cx| {
                        this.with_pane_if_alive(pane_id, |this| {
                            if this.editor_scrollbar_opacity_epoch != epoch {
                                return true;
                            }

                            let diff = this.editor_scrollbar_opacity_target
                                - this.editor_scrollbar_opacity;
                            if diff.abs() <= 0.01 {
                                this.editor_scrollbar_opacity =
                                    this.editor_scrollbar_opacity_target;
                                this.editor_scrollbar_opacity_task = None;
                                cx.notify();
                                return true;
                            }

                            this.editor_scrollbar_opacity += diff * step;
                            cx.notify();
                            false
                        })
                        .unwrap_or(true)
                    })
                    .unwrap_or(true);

                if done {
                    return;
                }

                cx.background_executor()
                    .timer(Duration::from_millis(frame_ms))
                    .await;
            }
        }));
    }

    fn sync_editor_scrollbar_width(&mut self, cx: &mut Context<Self>) {
        let target = self.desired_editor_scrollbar_width();
        if !self.animations_enabled() {
            if self.editor_scrollbar_width != target {
                cx.notify();
            }
            self.editor_scrollbar_width_epoch = self.editor_scrollbar_width_epoch.wrapping_add(1);
            self.editor_scrollbar_width_task = None;
            self.editor_scrollbar_width = target;
            self.editor_scrollbar_width_target = target;
            return;
        }

        if (self.editor_scrollbar_width_target - target).abs() > 0.001 {
            self.editor_scrollbar_width_target = target;
        } else if self.editor_scrollbar_width_task.is_some()
            || (self.editor_scrollbar_width - target).abs() <= 0.01
        {
            return;
        }

        self.editor_scrollbar_width_epoch += 1;
        let epoch = self.editor_scrollbar_width_epoch;
        let duration_ms = self.styles.self_drawn.scrollbar.width_animation_ms.max(1);
        let frame_ms = self.styles.self_drawn.scrollbar.animation_frame_ms.max(1);
        let step = (frame_ms as f32 / duration_ms as f32).clamp(0.08, 1.0);

        let pane_id = self.current_pane_id();
        self.editor_scrollbar_width_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let done = this
                    .update(cx, |this, cx| {
                        this.with_pane_if_alive(pane_id, |this| {
                            if this.editor_scrollbar_width_epoch != epoch {
                                return true;
                            }

                            let diff =
                                this.editor_scrollbar_width_target - this.editor_scrollbar_width;
                            if diff.abs() <= 0.01 {
                                this.editor_scrollbar_width = this.editor_scrollbar_width_target;
                                this.editor_scrollbar_width_task = None;
                                cx.notify();
                                return true;
                            }

                            this.editor_scrollbar_width += diff * step;
                            cx.notify();
                            false
                        })
                        .unwrap_or(true)
                    })
                    .unwrap_or(true);

                if done {
                    return;
                }

                cx.background_executor()
                    .timer(Duration::from_millis(frame_ms))
                    .await;
            }
        }));
    }

    fn cancel_editor_scrollbar_idle_fade(&mut self) {
        self.editor_scrollbar_idle_epoch += 1;
        self.editor_scrollbar_idle_task = None;
    }

    fn schedule_editor_scrollbar_idle_fade(&mut self, cx: &mut Context<Self>) {
        if !self.editor_scrollbar_can_show() {
            self.editor_scrollbar_revealed = false;
            self.cancel_editor_scrollbar_idle_fade();
            self.sync_editor_scrollbar_opacity(cx);
            return;
        }

        self.editor_scrollbar_idle_epoch += 1;
        let epoch = self.editor_scrollbar_idle_epoch;
        let delay_ms = self.styles.self_drawn.scrollbar.idle_delay_ms;
        let pane_id = self.current_pane_id();
        self.editor_scrollbar_idle_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay_ms))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.with_pane_if_alive(pane_id, |this| {
                    if this.editor_scrollbar_idle_epoch != epoch {
                        return;
                    }

                    this.editor_scrollbar_idle_task = None;
                    if !scrollbar::editor_scrollbar_idle_fade_allowed(
                        this.editor_scrollbar_hovered,
                        this.editor_scrollbar_drag.is_some(),
                        this.minimap_state.is_dragging(),
                    ) {
                        // Keep checking so cancelling a minimap drag without mouse-up can still fade.
                        if this.minimap_state.is_dragging()
                            && !this.editor_scrollbar_hovered
                            && this.editor_scrollbar_drag.is_none()
                        {
                            this.schedule_editor_scrollbar_idle_fade(cx);
                        }
                        return;
                    }

                    this.editor_scrollbar_revealed = false;
                    this.sync_editor_scrollbar_opacity(cx);
                });
            });
        }));
    }

    pub(crate) fn reveal_editor_scrollbar(&mut self, cx: &mut Context<Self>) {
        if !self.editor_scrollbar_can_show() {
            return;
        }

        self.editor_scrollbar_revealed = true;
        self.cancel_editor_scrollbar_idle_fade();
        let target = self.desired_editor_scrollbar_opacity();
        self.editor_scrollbar_opacity_epoch = self.editor_scrollbar_opacity_epoch.wrapping_add(1);
        self.editor_scrollbar_opacity_task = None;
        self.editor_scrollbar_opacity = target;
        self.editor_scrollbar_opacity_target = target;
        if !self.editor_scrollbar_hovered && self.editor_scrollbar_drag.is_none() {
            self.schedule_editor_scrollbar_idle_fade(cx);
        }
        cx.notify();
    }

    pub(crate) fn set_editor_scrollbar_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if self.editor_scrollbar_hovered == hovered {
            return;
        }

        self.editor_scrollbar_hovered = hovered;
        if hovered {
            self.cancel_editor_scrollbar_idle_fade();
        } else if self.editor_scrollbar_revealed && self.editor_scrollbar_drag.is_none() {
            self.schedule_editor_scrollbar_idle_fade(cx);
        }
        self.sync_editor_scrollbar_opacity(cx);
        self.sync_editor_scrollbar_width(cx);
    }

    pub(crate) fn start_editor_scrollbar_drag(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some((thumb_top, _)) = self.editor_scrollbar_thumb_geometry() else {
            return;
        };
        let track_top = self.editor_scrollbar_track_top();
        let max_scroll = self.editor_scrollbar_max_scroll();
        if max_scroll <= 0.0 {
            return;
        }

        self.cancel_pending_scroll_navigation();
        self.editor_scrollbar_revealed = true;
        self.cancel_editor_scrollbar_idle_fade();
        self.editor_scrollbar_drag = Some(EditorScrollbarDragState {
            start_position_y: f32::from(position.y),
            start_thumb_top: (thumb_top - track_top).max(0.0),
            position_y: f32::from(position.y),
        });
        self.editor_scrollbar_hovered = true;
        self.sync_editor_scrollbar_opacity(cx);
        self.sync_editor_scrollbar_width(cx);
        cx.notify();
    }

    pub(crate) fn update_editor_scrollbar_drag(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editor_scrollbar_drag.is_none() {
            return false;
        }

        self.pending_editor_scrollbar_drag_position = Some(position);
        if self.editor_scrollbar_drag_task.is_none() {
            if let Some(position) = self.pending_editor_scrollbar_drag_position.take() {
                self.apply_editor_scrollbar_drag_position(position, cx);
            }
            let pane_id = self.current_pane_id();
            self.editor_scrollbar_drag_task = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(16))
                        .await;
                    let keep_running = this
                        .update(cx, |this, cx| {
                            this.with_pane_if_alive(pane_id, |this| {
                                if this.editor_scrollbar_drag.is_none() {
                                    this.pending_editor_scrollbar_drag_position = None;
                                    this.editor_scrollbar_drag_task = None;
                                    return false;
                                }
                                if let Some(position) =
                                    this.pending_editor_scrollbar_drag_position.take()
                                {
                                    this.apply_editor_scrollbar_drag_position(position, cx);
                                }
                                true
                            })
                            .unwrap_or(false)
                        })
                        .unwrap_or(false);
                    if !keep_running {
                        return;
                    }
                }
            }));
        }
        true
    }

    fn apply_editor_scrollbar_drag_position(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.editor_scrollbar_drag.as_mut() else {
            return;
        };
        drag.position_y = f32::from(position.y);
        self.hide_line_format_toolbar_for_scroll(cx);
        self.refresh_editor_scrollbar_drag_after_layout();
        self.update_toolbar_visibility_for_scroll(cx);
        cx.notify();
    }

    pub(crate) fn stop_editor_scrollbar_drag(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.editor_scrollbar_drag.is_some() {
            self.apply_editor_scrollbar_drag_position(position, cx);
        }
        self.pending_editor_scrollbar_drag_position = None;
        self.editor_scrollbar_drag_task = None;
        if self.editor_scrollbar_drag.take().is_none() {
            return false;
        }

        self.editor_scrollbar_hovered = self.editor_scrollbar_region_contains(position);
        if self.editor_scrollbar_hovered {
            self.cancel_editor_scrollbar_idle_fade();
        } else if self.editor_scrollbar_revealed {
            self.schedule_editor_scrollbar_idle_fade(cx);
        }
        self.sync_editor_scrollbar_opacity(cx);
        self.sync_editor_scrollbar_width(cx);
        cx.notify();
        true
    }

    fn code_block_horizontal_scrollbar_active_line(&self) -> Option<usize> {
        self.code_block_horizontal_scrollbar_drag
            .map(|drag| drag.start_line)
            .or_else(|| {
                (self.editor_uses_horizontal_text_scroll()
                    && self.hovered_editor_position.is_some()
                    && self
                        .code_block_horizontal_scrollbars
                        .iter()
                        .any(|geometry| {
                            geometry.start_line == NON_MARKDOWN_HORIZONTAL_SCROLL_TARGET
                        }))
                .then_some(NON_MARKDOWN_HORIZONTAL_SCROLL_TARGET)
            })
            .or_else(|| {
                self.hovering_code_block_start.filter(|start_line| {
                    self.code_block_horizontal_scrollbars
                        .iter()
                        .any(|geometry| geometry.start_line == *start_line)
                })
            })
    }

    fn desired_code_block_horizontal_scrollbar_opacity(&self) -> f32 {
        code_block_horizontal_scrollbar_target_opacity(
            self.code_block_horizontal_scrollbar_active_line(),
            self.code_block_horizontal_scrollbar_hovered,
            self.code_block_horizontal_scrollbar_drag.is_some(),
            self.styles.self_drawn.scrollbar.opacity,
            self.styles.self_drawn.scrollbar.hover_opacity,
        )
    }

    fn desired_code_block_horizontal_scrollbar_thickness(&self) -> f32 {
        crate::ui::self_drawn::ScrollbarControl::new(self.styles.self_drawn.scrollbar, 1.0).width(
            self.code_block_horizontal_scrollbar_hovered.is_some()
                || self.code_block_horizontal_scrollbar_drag.is_some(),
        )
    }

    pub(crate) fn sync_code_block_horizontal_scrollbar(&mut self, cx: &mut Context<Self>) {
        if let Some(active_line) = self.code_block_horizontal_scrollbar_active_line() {
            self.code_block_horizontal_scrollbar_visible_line = Some(active_line);
        }
        self.sync_code_block_horizontal_scrollbar_opacity(cx);
        self.sync_code_block_horizontal_scrollbar_thickness(cx);
    }

    fn sync_code_block_horizontal_scrollbar_opacity(&mut self, cx: &mut Context<Self>) {
        let target = self.desired_code_block_horizontal_scrollbar_opacity();
        if !self.animations_enabled() {
            if self.code_block_horizontal_scrollbar_opacity != target {
                cx.notify();
            }
            self.code_block_horizontal_scrollbar_opacity_epoch = self
                .code_block_horizontal_scrollbar_opacity_epoch
                .wrapping_add(1);
            self.code_block_horizontal_scrollbar_opacity_task = None;
            self.code_block_horizontal_scrollbar_opacity = target;
            self.code_block_horizontal_scrollbar_opacity_target = target;
            if target <= 0.01 {
                self.code_block_horizontal_scrollbar_visible_line = None;
            }
            return;
        }
        if (self.code_block_horizontal_scrollbar_opacity_target - target).abs() > 0.001 {
            self.code_block_horizontal_scrollbar_opacity_target = target;
        } else if self.code_block_horizontal_scrollbar_opacity_task.is_some()
            || (self.code_block_horizontal_scrollbar_opacity - target).abs() <= 0.01
        {
            return;
        }

        self.code_block_horizontal_scrollbar_opacity_epoch = self
            .code_block_horizontal_scrollbar_opacity_epoch
            .wrapping_add(1);
        let epoch = self.code_block_horizontal_scrollbar_opacity_epoch;
        let frame_ms = self.styles.self_drawn.scrollbar.animation_frame_ms.max(1);
        let duration_ms = self.styles.self_drawn.scrollbar.fade_animation_ms.max(1);
        let step = (frame_ms as f32 / duration_ms as f32).clamp(0.08, 1.0);
        let pane_id = self.current_pane_id();
        self.code_block_horizontal_scrollbar_opacity_task =
            Some(cx.spawn(async move |this, cx| {
                loop {
                    let done = this
                        .update(cx, |this, cx| {
                            this.with_pane_if_alive(pane_id, |this| {
                                if this.code_block_horizontal_scrollbar_opacity_epoch != epoch {
                                    return true;
                                }
                                let diff = this.code_block_horizontal_scrollbar_opacity_target
                                    - this.code_block_horizontal_scrollbar_opacity;
                                if diff.abs() <= 0.01 {
                                    this.code_block_horizontal_scrollbar_opacity =
                                        this.code_block_horizontal_scrollbar_opacity_target;
                                    if this.code_block_horizontal_scrollbar_opacity <= 0.01 {
                                        this.code_block_horizontal_scrollbar_visible_line = None;
                                    }
                                    this.code_block_horizontal_scrollbar_opacity_task = None;
                                    cx.notify();
                                    return true;
                                }
                                this.code_block_horizontal_scrollbar_opacity += diff * step;
                                cx.notify();
                                false
                            })
                            .unwrap_or(true)
                        })
                        .unwrap_or(true);
                    if done {
                        return;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(frame_ms))
                        .await;
                }
            }));
    }

    fn sync_code_block_horizontal_scrollbar_thickness(&mut self, cx: &mut Context<Self>) {
        let target = self.desired_code_block_horizontal_scrollbar_thickness();
        if !self.animations_enabled() {
            if self.code_block_horizontal_scrollbar_thickness != target {
                cx.notify();
            }
            self.code_block_horizontal_scrollbar_thickness_epoch = self
                .code_block_horizontal_scrollbar_thickness_epoch
                .wrapping_add(1);
            self.code_block_horizontal_scrollbar_thickness_task = None;
            self.code_block_horizontal_scrollbar_thickness = target;
            self.code_block_horizontal_scrollbar_thickness_target = target;
            return;
        }
        if (self.code_block_horizontal_scrollbar_thickness_target - target).abs() > 0.001 {
            self.code_block_horizontal_scrollbar_thickness_target = target;
        } else if self
            .code_block_horizontal_scrollbar_thickness_task
            .is_some()
            || (self.code_block_horizontal_scrollbar_thickness - target).abs() <= 0.01
        {
            return;
        }

        self.code_block_horizontal_scrollbar_thickness_epoch = self
            .code_block_horizontal_scrollbar_thickness_epoch
            .wrapping_add(1);
        let epoch = self.code_block_horizontal_scrollbar_thickness_epoch;
        let frame_ms = self.styles.self_drawn.scrollbar.animation_frame_ms.max(1);
        let duration_ms = self.styles.self_drawn.scrollbar.width_animation_ms.max(1);
        let step = (frame_ms as f32 / duration_ms as f32).clamp(0.08, 1.0);
        let pane_id = self.current_pane_id();
        self.code_block_horizontal_scrollbar_thickness_task =
            Some(cx.spawn(async move |this, cx| {
                loop {
                    let done = this
                        .update(cx, |this, cx| {
                            this.with_pane_if_alive(pane_id, |this| {
                                if this.code_block_horizontal_scrollbar_thickness_epoch != epoch {
                                    return true;
                                }
                                let diff = this.code_block_horizontal_scrollbar_thickness_target
                                    - this.code_block_horizontal_scrollbar_thickness;
                                if diff.abs() <= 0.01 {
                                    this.code_block_horizontal_scrollbar_thickness =
                                        this.code_block_horizontal_scrollbar_thickness_target;
                                    this.code_block_horizontal_scrollbar_thickness_task = None;
                                    cx.notify();
                                    return true;
                                }
                                this.code_block_horizontal_scrollbar_thickness += diff * step;
                                cx.notify();
                                false
                            })
                            .unwrap_or(true)
                        })
                        .unwrap_or(true);
                    if done {
                        return;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(frame_ms))
                        .await;
                }
            }));
    }

    fn code_block_horizontal_scrollbar_at_position(
        &self,
        position: Point<Pixels>,
    ) -> Option<CodeBlockHorizontalScrollbarGeometry> {
        self.code_block_horizontal_scrollbars
            .iter()
            .find(|geometry| geometry.track_bounds.contains(&position))
            .copied()
    }

    pub(crate) fn code_block_horizontal_scrollbar_overlay_geometry(
        &self,
    ) -> Option<CodeBlockHorizontalScrollbarOverlayGeometry> {
        let active_line = self
            .code_block_horizontal_scrollbar_drag
            .map(|drag| drag.start_line)
            .or_else(|| {
                let position = self.hovered_editor_position?;
                if self.editor_uses_horizontal_text_scroll()
                    && self
                        .code_block_horizontal_scrollbars
                        .iter()
                        .any(|geometry| {
                            geometry.start_line == NON_MARKDOWN_HORIZONTAL_SCROLL_TARGET
                        })
                {
                    return Some(NON_MARKDOWN_HORIZONTAL_SCROLL_TARGET);
                }
                self.code_block_hover_areas
                    .iter()
                    .find(|(bounds, _)| bounds.contains(&position))
                    .map(|(_, start_line)| *start_line)
            })
            .or_else(|| {
                (self.code_block_horizontal_scrollbar_opacity > 0.01)
                    .then_some(self.code_block_horizontal_scrollbar_visible_line)
                    .flatten()
            })?;
        let geometry = self
            .code_block_horizontal_scrollbars
            .iter()
            .find(|geometry| geometry.start_line == active_line)?;
        let origin_x = f32::from(self.content_origin.x);
        let origin_y = f32::from(self.content_origin.y);
        let track_left = f32::from(geometry.track_bounds.origin.x) - origin_x;
        let track_top = f32::from(geometry.track_bounds.origin.y) - origin_y;
        let track_height = f32::from(geometry.track_bounds.size.height);
        let thumb_left =
            f32::from(geometry.thumb_bounds.origin.x) - f32::from(geometry.track_bounds.origin.x);
        let thumb_height = self
            .scaled(
                self.code_block_horizontal_scrollbar_thickness
                    .max(self.styles.self_drawn.scrollbar.width_px),
            )
            .min(track_height);
        Some(CodeBlockHorizontalScrollbarOverlayGeometry {
            track_left,
            track_top,
            track_width: f32::from(geometry.track_bounds.size.width),
            track_height,
            thumb_left,
            thumb_width: f32::from(geometry.thumb_bounds.size.width),
            thumb_height,
            opacity: self.code_block_horizontal_scrollbar_opacity.clamp(0.0, 1.0),
        })
    }

    pub(crate) fn set_code_block_horizontal_scrollbar_hovered(
        &mut self,
        hovered: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if self.code_block_horizontal_scrollbar_hovered == hovered {
            return;
        }
        self.code_block_horizontal_scrollbar_hovered = hovered;
        self.sync_code_block_horizontal_scrollbar(cx);
    }

    pub(crate) fn start_code_block_horizontal_scrollbar_drag(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(geometry) = self
            .code_block_horizontal_scrollbars
            .iter()
            .find(|geometry| geometry.thumb_bounds.contains(&position))
            .copied()
        else {
            return false;
        };
        self.code_block_horizontal_scrollbar_drag = Some(CodeBlockHorizontalScrollbarDragState {
            start_line: geometry.start_line,
            start_position_x: f32::from(position.x),
            start_thumb_left: f32::from(geometry.thumb_bounds.origin.x)
                - f32::from(geometry.track_bounds.origin.x),
            track_travel: geometry.track_travel,
            max_scroll: geometry.max_scroll,
        });
        self.code_block_horizontal_scrollbar_hovered = Some(geometry.start_line);
        self.code_block_horizontal_scrollbar_visible_line = Some(geometry.start_line);
        self.sync_code_block_horizontal_scrollbar(cx);
        cx.notify();
        true
    }

    pub(crate) fn update_code_block_horizontal_scrollbar_drag(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.code_block_horizontal_scrollbar_drag.is_none() {
            return false;
        }
        self.pending_code_block_horizontal_scrollbar_drag_position = Some(position);
        if self.code_block_horizontal_scrollbar_drag_task.is_none() {
            self.apply_code_block_horizontal_scrollbar_drag_position(position, cx);
            self.pending_code_block_horizontal_scrollbar_drag_position = None;
            let pane_id = self.current_pane_id();
            self.code_block_horizontal_scrollbar_drag_task =
                Some(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(16))
                            .await;
                        let keep_running = this
                            .update(cx, |this, cx| {
                                this.with_pane_if_alive(pane_id, |this| {
                                    if this.code_block_horizontal_scrollbar_drag.is_none() {
                                        this.pending_code_block_horizontal_scrollbar_drag_position =
                                            None;
                                        this.code_block_horizontal_scrollbar_drag_task = None;
                                        return false;
                                    }
                                    if let Some(position) = this
                                        .pending_code_block_horizontal_scrollbar_drag_position
                                        .take()
                                    {
                                        this.apply_code_block_horizontal_scrollbar_drag_position(
                                            position, cx,
                                        );
                                    }
                                    true
                                })
                                .unwrap_or(false)
                            })
                            .unwrap_or(false);
                        if !keep_running {
                            return;
                        }
                    }
                }));
        }
        true
    }

    fn apply_code_block_horizontal_scrollbar_drag_position(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.code_block_horizontal_scrollbar_drag else {
            return;
        };
        let delta_x = f32::from(position.x) - drag.start_position_x;
        let thumb_left = (drag.start_thumb_left + delta_x).clamp(0.0, drag.track_travel);
        let offset = if drag.track_travel <= 0.0 {
            0.0
        } else {
            thumb_left / drag.track_travel * drag.max_scroll
        };
        if self.set_code_block_horizontal_offset(drag.start_line, offset) {
            self.hide_line_format_toolbar_for_scroll(cx);
            cx.notify();
        }
    }

    pub(crate) fn stop_code_block_horizontal_scrollbar_drag(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.code_block_horizontal_scrollbar_drag.is_some() {
            self.apply_code_block_horizontal_scrollbar_drag_position(position, cx);
        }
        self.pending_code_block_horizontal_scrollbar_drag_position = None;
        self.code_block_horizontal_scrollbar_drag_task = None;
        if self.code_block_horizontal_scrollbar_drag.take().is_none() {
            return false;
        }
        self.hovering_code_block_start = self
            .code_block_hover_areas
            .iter()
            .find(|(bounds, _)| bounds.contains(&position))
            .map(|(_, start_line)| *start_line);
        self.code_block_horizontal_scrollbar_hovered = self
            .code_block_horizontal_scrollbar_at_position(position)
            .map(|geometry| geometry.start_line);
        self.sync_code_block_horizontal_scrollbar(cx);
        cx.notify();
        true
    }

    pub(crate) fn clear_code_block_horizontal_scrollbar_hover(&mut self, cx: &mut Context<Self>) {
        if self.code_block_horizontal_scrollbar_drag.is_some() {
            return;
        }
        let changed = self.hovering_code_block_start.take().is_some()
            || self
                .code_block_horizontal_scrollbar_hovered
                .take()
                .is_some();
        if changed {
            self.sync_generated_preview_action_opacity(cx);
            self.sync_code_block_horizontal_scrollbar(cx);
            cx.notify();
        }
    }

    pub(crate) fn sidebar_target_width(&self) -> f32 {
        self.active_sidebar_custom_width()
            .unwrap_or_else(|| self.scaled(self.styles.sidebar.sidebar_width_px))
    }

    /// The custom width shared by all left sidebar modes.
    pub(crate) fn active_sidebar_custom_width(&self) -> Option<f32> {
        self.sidebar_custom_width
    }

    pub(crate) fn set_active_sidebar_custom_width(&mut self, width: f32) {
        self.sidebar_custom_width = Some(width);
    }

    pub(crate) fn sidebar_width(&self) -> f32 {
        self.sidebar_display_width.max(0.0)
    }

    pub(crate) fn sidebar_layout_width(&self) -> f32 {
        if self.sidebar_resizing {
            self.sidebar_display_width.max(0.0)
        } else if self.sidebar_width_task.is_some() {
            self.sidebar_layout_width.max(0.0)
        } else {
            self.sidebar_display_width.max(0.0)
        }
    }

    pub(crate) fn should_render_sidebar_panel(&self) -> bool {
        (self.sidebar_visible && self.has_sidebar_workspace())
            || self.sidebar_width_task.is_some()
            || self.sidebar_width() > 0.5
            || self.workspace_search_panel_width() > 0.5
    }

    pub(crate) fn utility_panel_target_width(&self) -> f32 {
        match self.utility_panel {
            Some(RightUtilityPanel::Outline) => self
                .outline_panel_custom_width
                .unwrap_or_else(|| self.outline_panel_preferred_width()),
            Some(panel) => self
                .utility_panel_custom_width_for(panel)
                .unwrap_or_else(|| self.scaled(self.styles.utility_panel.utility_panel_width_px)),
            None => self.scaled(self.styles.utility_panel.utility_panel_width_px),
        }
    }

    pub(crate) fn utility_panel_resize_bounds_for(&self, panel: RightUtilityPanel) -> (f32, f32) {
        if panel == RightUtilityPanel::Outline {
            self.outline_panel_resize_bounds()
        } else {
            (
                self.scaled(self.styles.utility_panel.utility_panel_resize_min_width_px),
                self.scaled(self.styles.utility_panel.utility_panel_resize_max_width_px),
            )
        }
    }

    pub(crate) fn utility_panel_custom_width_for(&self, panel: RightUtilityPanel) -> Option<f32> {
        match panel {
            RightUtilityPanel::Info => self.info_panel_custom_width,
            RightUtilityPanel::Outline => self.outline_panel_custom_width,
        }
    }

    pub(crate) fn set_utility_panel_custom_width_for(
        &mut self,
        panel: RightUtilityPanel,
        width: Option<f32>,
    ) {
        match panel {
            RightUtilityPanel::Info => self.info_panel_custom_width = width,
            RightUtilityPanel::Outline => self.outline_panel_custom_width = width,
        }
    }

    pub(crate) fn active_resizable_utility_panel(&self) -> Option<RightUtilityPanel> {
        self.displayed_utility_panel.or(self.utility_panel)
    }

    pub(crate) fn utility_panel_width(&self) -> f32 {
        self.utility_panel_display_width.max(0.0)
    }

    pub(crate) fn utility_panel_layout_width(&self) -> f32 {
        if self.utility_panel_resizing {
            self.utility_panel_display_width.max(0.0)
        } else if self.utility_panel_width_task.is_some() {
            self.utility_panel_layout_width.max(0.0)
        } else {
            self.utility_panel_display_width.max(0.0)
        }
    }

    pub(crate) fn should_render_utility_panel(&self) -> bool {
        self.displayed_utility_panel.is_some()
            && (self.utility_panel_width_task.is_some() || self.utility_panel_width() > 0.5)
    }

    pub(crate) fn is_utility_panel_active(&self, panel: RightUtilityPanel) -> bool {
        self.utility_panel == Some(panel)
    }

    pub(crate) fn theme_debugger_target_width(&self) -> f32 {
        self.scaled(theme_debugger::THEME_DEBUGGER_WIDTH_PX)
    }

    pub(crate) fn theme_debugger_width(&self) -> f32 {
        self.theme_debugger_display_width.max(0.0)
    }

    pub(crate) fn theme_debugger_layout_width(&self) -> f32 {
        if self.theme_debugger_width_task.is_some() {
            self.theme_debugger_width_target.max(0.0)
        } else {
            self.theme_debugger_display_width.max(0.0)
        }
    }

    pub(crate) fn should_render_theme_debugger_panel(&self) -> bool {
        !self.focused_pane_active_tab_is_terminal()
            && self.displayed_theme_debugger
            && (self.theme_debugger_width_task.is_some() || self.theme_debugger_width() > 0.5)
    }

    pub(crate) fn should_render_right_panels(&self) -> bool {
        self.should_render_theme_debugger_panel() || self.should_render_utility_panel()
    }

    pub(crate) fn set_sidebar_width_immediately(&mut self, width: f32) {
        self.sidebar_width_epoch += 1;
        self.sidebar_display_width = width.max(0.0);
        self.sidebar_layout_width = self.sidebar_display_width;
        self.sidebar_width_target = self.sidebar_display_width;
        self.sidebar_width_task = None;
    }

    pub(crate) fn set_utility_panel_width_immediately(&mut self, width: f32) {
        self.utility_panel_width_epoch += 1;
        self.utility_panel_display_width = width.max(0.0);
        self.utility_panel_layout_width = self.utility_panel_display_width;
        self.utility_panel_width_target = self.utility_panel_display_width;
        self.utility_panel_width_task = None;
    }

    pub(crate) fn sync_panel_display_state(&mut self) {
        self.set_workspace_search_width_immediately(self.workspace_search_target_width());
        let sidebar_width = if self.sidebar_visible {
            self.sidebar_target_width()
        } else {
            0.0
        };
        self.sidebar_display_width = sidebar_width;
        self.sidebar_layout_width = sidebar_width;
        self.sidebar_width_target = sidebar_width;
        self.sidebar_width_task = None;

        let file_list_width = if self.file_list_visible {
            self.file_list_target_width()
        } else {
            0.0
        };
        self.file_list_display_width = file_list_width;
        self.file_list_layout_width = file_list_width;
        self.file_list_width_target = file_list_width;
        self.file_list_width_task = None;

        self.displayed_utility_panel = self.utility_panel;
        let utility_width = if self.utility_panel.is_some() {
            self.utility_panel_target_width()
        } else {
            0.0
        };
        self.utility_panel_display_width = utility_width;
        self.utility_panel_layout_width = utility_width;
        self.utility_panel_width_target = utility_width;
        self.utility_panel_width_task = None;

        self.displayed_theme_debugger = self.theme_debugger_visible;
        let theme_debugger_width = if self.theme_debugger_visible {
            self.theme_debugger_target_width()
        } else {
            0.0
        };
        self.theme_debugger_display_width = theme_debugger_width;
        self.theme_debugger_width_target = theme_debugger_width;
        self.theme_debugger_width_task = None;
    }

    pub(crate) fn sync_sidebar_width_animation(&mut self, cx: &mut Context<Self>) {
        let visible = self.sidebar_visible && self.has_sidebar_workspace();
        if !self.animations_enabled() {
            self.sidebar_width_epoch = self.sidebar_width_epoch.wrapping_add(1);
            self.set_sidebar_width_immediately(if visible {
                self.sidebar_target_width()
            } else {
                0.0
            });
            return;
        }
        let target = if visible {
            self.sidebar_target_width()
        } else {
            0.0
        };
        if (self.sidebar_display_width - target).abs() <= 0.01
            && (self.sidebar_width_target - target).abs() <= 0.01
        {
            self.sidebar_display_width = target;
            self.sidebar_width_target = target;
            return;
        }

        let start = self.sidebar_display_width;
        self.sidebar_width_target = target;
        self.sidebar_layout_width = if target > start { target } else { start };
        self.sidebar_width_epoch += 1;
        let epoch = self.sidebar_width_epoch;
        let duration_ms = self.styles.sidebar.sidebar_visibility_animation_ms.max(1);
        self.sidebar_width_task = Some(cx.spawn(async move |this, cx| {
            let started_at = Instant::now();
            loop {
                let t = (started_at.elapsed().as_secs_f32() * 1000.0 / duration_ms as f32)
                    .clamp(0.0, 1.0);
                let ease = ease_in_out_cubic(t);
                let done = this
                    .update(cx, |this, cx| {
                        if this.sidebar_width_epoch != epoch {
                            return true;
                        }

                        this.sidebar_display_width = start + (target - start) * ease;
                        if t >= 1.0 {
                            this.sidebar_display_width = target;
                            this.sidebar_width_task = None;
                            this.notify_panel_presentation(cx);
                            return true;
                        }

                        this.notify_panel_presentation(cx);
                        false
                    })
                    .unwrap_or(true);
                if done {
                    return;
                }

                cx.background_executor()
                    .timer(Duration::from_millis(PANEL_ANIMATION_FRAME_MS))
                    .await;
            }
        }));
    }

    pub(crate) fn sync_utility_panel_width_animation(&mut self, cx: &mut Context<Self>) {
        if !self.animations_enabled() {
            self.utility_panel_width_epoch = self.utility_panel_width_epoch.wrapping_add(1);
            self.displayed_utility_panel = self.utility_panel;
            self.set_utility_panel_width_immediately(if self.utility_panel.is_some() {
                self.utility_panel_target_width()
            } else {
                0.0
            });
            return;
        }
        if self.utility_panel.is_some() {
            self.displayed_utility_panel = self.utility_panel;
        }

        let target = if self.utility_panel.is_some() {
            self.utility_panel_target_width()
        } else {
            0.0
        };

        if (self.utility_panel_display_width - target).abs() <= 0.01
            && (self.utility_panel_width_target - target).abs() <= 0.01
        {
            self.utility_panel_display_width = target;
            self.utility_panel_width_target = target;
            if target <= 0.01 {
                self.displayed_utility_panel = None;
            } else {
                self.displayed_utility_panel = self.utility_panel;
            }
            return;
        }

        let start = self.utility_panel_display_width;
        self.utility_panel_width_target = target;
        self.utility_panel_layout_width = if target > start { target } else { start };
        self.utility_panel_width_epoch += 1;
        let epoch = self.utility_panel_width_epoch;
        let duration_ms = self
            .styles
            .utility_panel
            .utility_panel_visibility_animation_ms
            .max(1);
        self.utility_panel_width_task = Some(cx.spawn(async move |this, cx| {
            let started_at = Instant::now();
            loop {
                let t = (started_at.elapsed().as_secs_f32() * 1000.0 / duration_ms as f32)
                    .clamp(0.0, 1.0);
                let ease = ease_in_out_cubic(t);
                let done = this
                    .update(cx, |this, cx| {
                        if this.utility_panel_width_epoch != epoch {
                            return true;
                        }

                        this.utility_panel_display_width = start + (target - start) * ease;
                        if t >= 1.0 {
                            this.utility_panel_display_width = target;
                            this.utility_panel_width_task = None;
                            if target <= 0.01 {
                                this.displayed_utility_panel = None;
                            } else {
                                this.displayed_utility_panel = this.utility_panel;
                            }
                            this.notify_panel_presentation(cx);
                            return true;
                        }

                        this.notify_panel_presentation(cx);
                        false
                    })
                    .unwrap_or(true);
                if done {
                    return;
                }

                cx.background_executor()
                    .timer(Duration::from_millis(PANEL_ANIMATION_FRAME_MS))
                    .await;
            }
        }));
    }

    pub(crate) fn sync_theme_debugger_width_animation(&mut self, cx: &mut Context<Self>) {
        if !self.animations_enabled() {
            self.theme_debugger_width_epoch = self.theme_debugger_width_epoch.wrapping_add(1);
            self.theme_debugger_display_width = if self.theme_debugger_visible {
                self.theme_debugger_target_width()
            } else {
                0.0
            };
            self.theme_debugger_width_target = self.theme_debugger_display_width;
            self.theme_debugger_width_task = None;
            self.displayed_theme_debugger = self.theme_debugger_visible;
            return;
        }
        if self.theme_debugger_visible {
            self.displayed_theme_debugger = true;
        }

        let target = if self.theme_debugger_visible {
            self.theme_debugger_target_width()
        } else {
            0.0
        };

        if (self.theme_debugger_display_width - target).abs() <= 0.01
            && (self.theme_debugger_width_target - target).abs() <= 0.01
        {
            self.theme_debugger_display_width = target;
            self.theme_debugger_width_target = target;
            if target <= 0.01 {
                self.displayed_theme_debugger = false;
            }
            return;
        }

        let start = self.theme_debugger_display_width;
        self.theme_debugger_width_target = target;
        self.theme_debugger_width_epoch += 1;
        let epoch = self.theme_debugger_width_epoch;
        let duration_ms = self
            .styles
            .utility_panel
            .utility_panel_visibility_animation_ms
            .max(1);
        self.theme_debugger_width_task = Some(cx.spawn(async move |this, cx| {
            let started_at = Instant::now();
            loop {
                let t = (started_at.elapsed().as_secs_f32() * 1000.0 / duration_ms as f32)
                    .clamp(0.0, 1.0);
                let ease = ease_in_out_cubic(t);
                let done = this
                    .update(cx, |this, cx| {
                        if this.theme_debugger_width_epoch != epoch {
                            return true;
                        }

                        this.theme_debugger_display_width = start + (target - start) * ease;
                        if t >= 1.0 {
                            this.theme_debugger_display_width = target;
                            this.theme_debugger_width_task = None;
                            if target <= 0.01 {
                                this.displayed_theme_debugger = false;
                            }
                            this.notify_panel_presentation(cx);
                            return true;
                        }

                        this.notify_panel_presentation(cx);
                        false
                    })
                    .unwrap_or(true);
                if done {
                    return;
                }

                cx.background_executor()
                    .timer(Duration::from_millis(PANEL_ANIMATION_FRAME_MS))
                    .await;
            }
        }));
    }

    pub(crate) fn update_toolbar_corner_hover(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        let left = f32::from(self.content_origin.x);
        let top = f32::from(self.content_origin.y);
        let right = (left + self.last_viewport_width.max(1.0)).max(left + 1.0);
        let bottom = (top + self.last_viewport_height.max(1.0)).max(top + 1.0);
        let content_left = self.last_content_left.max(left);
        let content_right = (self.last_content_left + self.last_text_width)
            .clamp(content_left, right.max(content_left));
        let x = f32::from(position.x);
        let y = f32::from(position.y);
        let toolbar_left = left + self.scaled(self.styles.toolbar.toolbar_offset_left_px);
        let toolbar_gap = self.scaled(self.styles.toolbar.toolbar_gap_px);
        let primary_btn_size = self.scaled(self.styles.toolbar.toolbar_primary_btn_size_px);
        let secondary_btn_size = self.scaled(self.styles.toolbar.toolbar_secondary_btn_size_px);
        let left_toolbar_right = toolbar_left + primary_btn_size + toolbar_gap + secondary_btn_size;
        let right_toolbar_left = right
            - self.scaled(self.styles.toolbar.toolbar_offset_left_px)
            - secondary_btn_size * 2.0
            - toolbar_gap;
        let toolbar_overlaps_content =
            left_toolbar_right > content_left || right_toolbar_left < content_right;
        let hovering_side_gutters =
            y >= top && y <= bottom && (x < content_left || x > content_right);
        let hovering_top_reveal = toolbar_overlaps_content
            && y >= top
            && y <= (top + self.scaled(self.styles.toolbar.toolbar_reveal_hover_height_px))
                .min(bottom)
            && x >= left
            && x <= right;
        // The outline rail and the editor scrollbar live in a strip at the right
        // edge. Hovering anywhere in that strip must keep the toolbar visible
        // (even when the document is full-width and the rail overlays content, so
        // a plain content-bounds test would otherwise treat it as "inside"). The
        // rail records its exact interactive width each frame.
        let right_edge_zone = self.outline_rail_zone_from_right.get().max(self.scaled(
            self.styles.self_drawn.scrollbar.right_margin_px
                + self.styles.self_drawn.scrollbar.hover_width_px,
        ));
        let hovering_right_edge = y >= top && y <= bottom && x >= right - right_edge_zone;
        let hovering = hovering_side_gutters
            || hovering_top_reveal
            || hovering_right_edge
            || self.outline_rail_hovered;
        if hovering {
            // Entering the reveal zone: show immediately and cancel any pending
            // delayed hide.
            self.toolbar_corner_hide_task = None;
            if self.toolbar_corner_hovered {
                return false;
            }
            self.toolbar_corner_hovered = true;
            self.sync_toolbar_opacity(cx);
            return true;
        }
        // Left the reveal zone (e.g. moved into the content): keep the revealed
        // toolbar for 2s instead of hiding immediately. Throttled so an already
        // pending hide is not restarted.
        if self.toolbar_corner_hovered && self.toolbar_corner_hide_task.is_none() {
            self.toolbar_corner_hide_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(2000))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.toolbar_corner_hide_task = None;
                    this.toolbar_corner_hovered = false;
                    this.sync_toolbar_opacity(cx);
                    cx.notify();
                });
            }));
        }
        false
    }

    pub(crate) fn queue_image_load(&mut self, path: String, cx: &mut Context<Self>) {
        if self.image_cache.contains_key(&path) {
            return;
        }

        let is_remote = self
            .active_tab_index()
            .is_some_and(|index| self.tabs[index].is_remote);
        let remote_source = if is_remote && !helpers::is_remote_image_url(&path) {
            let Some(workspace) = self.remote_workspace.as_ref() else {
                self.notify_error(
                    crate::i18n::remote_text(self.ui_language, "not_connected"),
                    cx,
                );
                return;
            };
            let Some(resource) = self
                .active_tab_index()
                .and_then(|index| {
                    let tab = &self.tabs[index];
                    tab.remote.as_ref().and_then(|state| {
                        remote::remote_link_source(
                            state,
                            tab.remote_binding_lost,
                            &workspace.destination,
                            &workspace.root,
                        )
                    })
                })
                .filter(|resource| resource.filesystem == *workspace.filesystem.identity())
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
        self.image_cache.insert(path.clone(), None);
        let source = navigation_io::DocumentContext::capture(self);
        let current_file = self.current_file_path.clone();
        let workspaces = self.workspaces.clone();
        let workspace_root = self.sidebar_root.clone();
        let entity_id = cx.entity_id();
        let request = navigation_io::begin_image_request(entity_id, source.pane_id(), &path);
        let operation_path = if remote_source.is_some() {
            remote::scheduler_key()
        } else {
            navigation_io::image_operation_path(&path, current_file.as_deref(), &workspace_root)
        };
        cx.spawn(async move |this, cx| {
            let image_path = path.clone();
            let remote_identity = remote_source
                .as_ref()
                .map(|(_, resource, _, generation)| (resource.filesystem.clone(), *generation));
            let result = crate::platform::fs_task::run_background_anyhow(
                "load document image",
                operation_path.clone(),
                move || {
                    if let Some((filesystem, source, root, _)) = remote_source {
                        let bytes = remote::read_remote_relative_file(
                            &filesystem,
                            &source,
                            &root,
                            &image_path,
                            64 * 1024 * 1024,
                        )?;
                        let extension = Path::new(&image_path)
                            .extension()
                            .and_then(|value| value.to_str());
                        helpers::load_render_image_from_bytes(&bytes, extension).map(Arc::new)
                    } else {
                        navigation_io::load_document_image(
                            &image_path,
                            current_file.as_deref(),
                            &workspace_root,
                            &workspaces,
                        )
                    }
                },
            )
            .await;
            this.update(cx, |editor, cx| {
                if remote_identity
                    .as_ref()
                    .is_some_and(|(identity, generation)| {
                        editor.remote_generation != *generation
                            || editor
                                .remote_workspace
                                .as_ref()
                                .is_none_or(|workspace| workspace.filesystem.identity() != identity)
                    })
                {
                    return;
                }
                if !navigation_io::image_request_is_current(
                    entity_id,
                    source.pane_id(),
                    &path,
                    &request,
                ) {
                    return;
                }
                editor.with_pane_if_alive(source.pane_id(), |editor| {
                    if !source.is_current(editor) {
                        if editor.image_cache.get(&path).is_some_and(Option::is_none) {
                            editor.image_cache.remove(&path);
                        }
                        return;
                    }
                    match result {
                        Ok(image) => {
                            editor.image_cache.insert(path, Some(image));
                        }
                        Err(error) => {
                            if file_watch::error_notification_due(
                                "load document image",
                                &operation_path,
                            ) {
                                eprintln!(
                                    "{}",
                                    crate::platform::fs_task::format_error(
                                        "load document image",
                                        &operation_path,
                                        format!("{error:#}")
                                    )
                                );
                            }
                        }
                    }
                    cx.notify();
                });
            })
            .ok();
        })
        .detach();
    }

    // ── Theme toggle ─────────────────────────────────────────────

    pub(crate) fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        let next = if self.theme_kind.is_dark() {
            self.app_settings.light_theme_kind()
        } else {
            self.app_settings.dark_theme_kind()
        };
        self.set_theme(next, cx);
    }

    pub(crate) fn sync_overlay_text_input_styles(&mut self, cx: &mut Context<Self>) {
        self.refresh_localized_inputs(cx);
        use crate::style::InputRole;

        // Visit the live root and stored slots without nesting pane swaps. During
        // a temporary swap, one stored slot contains the focused pane's inputs.
        let mut updated = std::collections::HashSet::new();
        for (query, replace) in
            std::iter::once((&self.search_query_editor, &self.search_replace_editor)).chain(
                self.panes.iter().map(|pane| {
                    (
                        &pane.state.search_query_editor,
                        &pane.state.search_replace_editor,
                    )
                }),
            )
        {
            for (editor, role) in [(query, InputRole::Search), (replace, InputRole::Replace)] {
                if let Some(editor) = editor
                    && updated.insert(editor.entity_id())
                {
                    let styles = self.styles.input_styles(role, self.ui_scale);
                    editor.update(cx, |input, cx| input.set_styles(styles, cx));
                }
            }
        }
        if let Some(editor) = &self.workspace_search_editor {
            let styles = self.workspace_search_text_input_styles();
            editor.update(cx, |input, cx| input.set_styles(styles, cx));
        }
        self.sync_sidebar_filter_input(cx);
        for editor in [
            &self.workspace_search_include_editor,
            &self.workspace_search_exclude_editor,
        ]
        .into_iter()
        .flatten()
        {
            let styles = self.workspace_search_filter_text_input_styles();
            editor.update(cx, |input, cx| input.set_styles(styles, cx));
        }
        if let Some(editor) = &self.quick_open_editor {
            let styles = self.quick_open_text_input_styles();
            editor.update(cx, |input, cx| input.set_styles(styles, cx));
        }
        if let Some(editor) = &self.command_palette_editor {
            let styles = self.quick_open_text_input_styles();
            editor.update(cx, |input, cx| input.set_styles(styles, cx));
        }
        if let Some(editor) = &self.language_picker_editor {
            let styles = self.search_menu_text_input_styles();
            editor.update(cx, |input, cx| input.set_styles(styles, cx));
        }
        if let Some(sidebar_edit) = &self.sidebar_edit {
            let styles = self.sidebar_edit_text_input_styles();
            sidebar_edit
                .editor()
                .update(cx, |input, cx| input.set_styles(styles, cx));
        }
        self.sync_settings_text_input_styles(cx);
        self.update_theme_debugger_input_styles(cx);
    }

    pub(crate) fn set_theme(&mut self, kind: ThemeKind, cx: &mut Context<Self>) {
        let target_editor_theme_mode = if kind.is_dark() == self.theme_kind.is_dark() {
            self.editor_theme_mode
        } else {
            self.app_settings
                .editor_theme_mode_for_appearance(kind.is_dark())
        };
        self.theme_color_transition_pending |= self.theme_kind != kind;
        self.theme_kind = kind;
        self.editor_theme_mode = target_editor_theme_mode;
        self.settings_theme_dark_mode = kind.is_dark();
        self.theme = crate::theme::apply_editor_theme_mode(
            &self.theme_kind.build(),
            self.editor_theme_mode,
            self.theme_kind.is_dark(),
        );
        // Persist the selection into settings BEFORE rebuilding styles:
        // refresh_theme_styles derives chrome (sidebar / utility panel /
        // settings) styles from app_settings.dark_theme_kind(), so a stale
        // value would leave those components rendered with the previous
        // theme until the next refresh.
        self.app_settings.theme = theme_kind_to_string(kind);
        if kind.is_dark() {
            self.app_settings.dark_theme = theme_kind_to_string(kind);
        } else {
            self.app_settings.light_theme = theme_kind_to_string(kind);
        }
        self.app_settings
            .set_editor_theme_mode_for_appearance(kind.is_dark(), self.editor_theme_mode);
        self.refresh_theme_styles(true, cx);
        self.app_settings.save();
        cx.notify();
    }

    pub(crate) fn theme_kind_for_appearance(&self, dark: bool) -> ThemeKind {
        if dark {
            self.app_settings.dark_theme_kind()
        } else {
            self.app_settings.light_theme_kind()
        }
    }

    pub(crate) fn set_theme_mode(
        &mut self,
        mode: app_settings::ThemeMode,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) {
        self.app_settings.theme_mode = mode.as_str().to_string();
        self.app_settings.save();
        if mode == app_settings::ThemeMode::Auto {
            self.system_appearance = Some(window.appearance());
            self.apply_system_appearance_theme(cx);
        }
        cx.notify();
    }

    /// Called every frame; only reacts when the OS appearance actually flips.
    pub(crate) fn sync_system_appearance(&mut self, window: &gpui::Window, cx: &mut Context<Self>) {
        let appearance = window.appearance();
        if self.system_appearance == Some(appearance) {
            return;
        }
        self.system_appearance = Some(appearance);
        if self.app_settings.theme_mode() == app_settings::ThemeMode::Auto {
            self.apply_system_appearance_theme(cx);
        }
    }

    fn apply_system_appearance_theme(&mut self, cx: &mut Context<Self>) {
        let dark = matches!(
            self.system_appearance,
            Some(gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark)
        );
        if dark == self.theme_kind.is_dark() {
            return;
        }
        let kind = self.theme_kind_for_appearance(dark);
        self.set_theme(kind, cx);
    }

    pub(crate) fn set_editor_theme_mode(&mut self, mode: EditorThemeMode, cx: &mut Context<Self>) {
        if self.editor_theme_mode == mode {
            return;
        }
        self.editor_theme_mode = mode;
        self.theme = crate::theme::apply_editor_theme_mode(
            &self.theme_kind.build(),
            self.editor_theme_mode,
            self.theme_kind.is_dark(),
        );
        self.refresh_theme_styles(true, cx);
        self.app_settings
            .set_editor_theme_mode_for_appearance(self.theme_kind.is_dark(), mode);
        self.finalize_settings_change(cx);
    }

    // ── File system watcher ─────────────────────────────────────

    pub(crate) fn notify_fs_error(
        &mut self,
        operation: &'static str,
        path: &Path,
        error: impl std::fmt::Display,
        cx: &mut Context<Self>,
    ) {
        if file_watch::error_notification_due(operation, path) {
            self.notify_diagnostic(
                crate::platform::fs_task::format_error(operation, path, error),
                cx,
            );
        } else {
            cx.notify();
        }
    }

    pub(crate) fn start_watching(&mut self, cx: &mut Context<Self>) {
        if self.embedded_editor {
            return;
        }
        // Workspace switch/close also enters here when the service is running.
        // Reject old index completions even after an away-and-back root switch.
        self.invalidate_workspace_search_index();
        // Abandon only the async waiter/lifetime token, never native state. A
        // local root must not reuse a service still blocked on the old mount.
        self._watcher_task = None;
        self._watcher_task = Some(cx.spawn(async move |this, cx| {
            let watcher = file_watch::WatchService::default();
            let mut last_error = None;
            loop {
                let Ok(request) = this.update(cx, |editor, _| {
                    let mut directories = HashSet::new();
                    if !editor.sidebar_root.as_os_str().is_empty() {
                        directories.insert(editor.sidebar_root.clone());
                        for dir in &editor.expanded_dirs {
                            if dir.starts_with(&editor.sidebar_root) && directories.len() < 64 {
                                directories.insert(dir.clone());
                            }
                        }
                        for item in editor.sidebar_items_cache.iter() {
                            if item.is_dir && directories.len() < 64 {
                                directories.insert(item.path.clone());
                            }
                        }
                    }
                    let file_list_dir = editor
                        .file_list_visible
                        .then(|| {
                            let dir = editor.file_list_effective_dir();
                            (!dir.as_os_str().is_empty()).then_some(dir)
                        })
                        .flatten();
                    file_watch::WatchRequest {
                        root: editor.sidebar_root.clone(),
                        directories,
                        file_list_dir,
                        documents: editor
                            .all_tabs()
                            .filter_map(|tab| tab.path.clone())
                            .collect(),
                    }
                }) else {
                    break;
                };
                file_watch::retire_abandoned(cx.background_executor());
                let root = request.root.clone();
                let outcome = watcher.poll(request).await;
                let is_would_block = outcome
                    .as_ref()
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock);
                let failed = !is_would_block
                    && outcome.as_ref().map_or(true, |batch| {
                        batch.contents.values().any(|observation| {
                            matches!(observation, file_watch::FileObservation::Unavailable(_))
                        })
                    });
                if this
                    .update(cx, |editor, cx| {
                        if editor.sidebar_root != root {
                            watcher.request_rescan();
                            return;
                        }
                        match outcome {
                            Ok(batch) => {
                                if !failed {
                                    last_error = None;
                                }
                                if let Some((
                                    path,
                                    file_watch::FileObservation::Unavailable(error),
                                )) = batch.contents.iter().find(|(_, observation)| {
                                    matches!(
                                        observation,
                                        file_watch::FileObservation::Unavailable(_)
                                    )
                                }) {
                                    let message = format!("Check {}: {error}", path.display());
                                    if last_error.as_ref() != Some(&message) {
                                        editor.notify_fs_error("Check file", path, error, cx);
                                        last_error = Some(message);
                                    }
                                }
                                if !batch.events.is_empty() {
                                    editor.handle_fs_notify_events(
                                        &batch.events,
                                        &batch.contents,
                                        cx,
                                    );
                                }
                                if !batch.documents_to_check.is_empty() {
                                    editor.handle_fs_events_with_structure_hint(
                                        &batch.documents_to_check,
                                        false,
                                        &batch.contents,
                                        cx,
                                    );
                                }
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                            Err(error) => {
                                let message = format!(
                                    "Watch files in {}: {error}. Background checks are paused.",
                                    root.display()
                                );
                                if last_error.as_ref() != Some(&message) {
                                    editor.notify_fs_error("Watch files", &root, &error, cx);
                                    last_error = Some(message);
                                }
                            }
                        }
                    })
                    .is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(if failed {
                        30_000
                    } else {
                        500
                    }))
                    .await;
            }
        }));
    }

    fn is_internal_temp_change_path(&self, path: &Path) -> bool {
        file_ops::is_atomic_write_temp_path(path)
    }

    fn path_contains_ignored_workspace_component(&self, path: &Path) -> bool {
        let Ok(relative_path) = path.strip_prefix(&self.sidebar_root) else {
            return false;
        };

        relative_path.components().any(|component| {
            let Some(name) = component.as_os_str().to_str() else {
                return false;
            };
            !name.is_empty()
                && name != "."
                && (name.starts_with('.')
                    || matches!(
                        name,
                        "node_modules" | "target" | "dist" | "build" | "coverage"
                    ))
        })
    }

    fn fs_rename_mappings(events: &[notify::Event]) -> Vec<(PathBuf, PathBuf)> {
        use notify::EventKind;
        use notify::event::{ModifyKind, RenameMode};

        let mut mappings = Vec::new();
        let mut pending_from = std::collections::HashMap::<usize, PathBuf>::new();
        for event in events {
            match &event.kind {
                EventKind::Modify(ModifyKind::Name(RenameMode::Both | RenameMode::Any))
                    if event.paths.len() >= 2 =>
                {
                    mappings.push((event.paths[0].clone(), event.paths[1].clone()));
                }
                EventKind::Modify(ModifyKind::Name(RenameMode::From)) => {
                    if let (Some(tracker), Some(path)) =
                        (event.attrs.tracker(), event.paths.first())
                    {
                        pending_from.insert(tracker, path.clone());
                    }
                }
                EventKind::Modify(ModifyKind::Name(RenameMode::To)) => {
                    if let (Some(tracker), Some(path)) =
                        (event.attrs.tracker(), event.paths.first())
                        && let Some(from) = pending_from.remove(&tracker)
                    {
                        mappings.push((from, path.clone()));
                    }
                }
                _ => {}
            }
        }
        mappings
    }

    fn handle_fs_notify_events(
        &mut self,
        events: &[notify::Event],
        contents: &HashMap<PathBuf, file_watch::FileObservation>,
        cx: &mut Context<Self>,
    ) {
        let mut renamed_any = false;
        for (from, to) in Self::fs_rename_mappings(events) {
            if from.starts_with(&self.sidebar_root) {
                self.rewrite_open_tab_paths_after_move(&from, &to);
                renamed_any = true;
            }
        }
        if renamed_any {
            session_store::persist_session(self);
        }
        let structure_changed = Self::fs_events_require_structure_refresh(events);
        let changed_paths = events
            .iter()
            .flat_map(|event| event.paths.iter().cloned())
            .collect::<Vec<_>>();
        self.handle_fs_events_with_structure_hint(&changed_paths, structure_changed, contents, cx);
    }

    fn fs_events_require_structure_refresh(events: &[notify::Event]) -> bool {
        events.iter().any(|event| {
            matches!(
                event.kind,
                notify::EventKind::Any
                    | notify::EventKind::Create(_)
                    | notify::EventKind::Remove(_)
                    | notify::EventKind::Modify(notify::event::ModifyKind::Name(_))
            )
        })
    }

    /// A rename outside the app arrives as "old path gone, new path appeared".
    /// Re-point saved tabs at the new path (matching by content) so the tab
    /// keeps tracking the same document instead of showing up as deleted.
    /// Returns the changed paths with the followed old paths dropped.
    fn follow_external_tab_renames(
        &mut self,
        changed_paths: Vec<PathBuf>,
        contents: &HashMap<PathBuf, file_watch::FileObservation>,
    ) -> Vec<PathBuf> {
        let vanished = changed_paths
            .iter()
            .filter(|path| {
                matches!(
                    contents.get(*path),
                    Some(file_watch::FileObservation::Missing)
                )
            })
            .cloned()
            .collect::<Vec<_>>();
        if vanished.is_empty() {
            return changed_paths;
        }
        let appeared = changed_paths
            .iter()
            .filter(|path| {
                contents
                    .get(*path)
                    .and_then(file_watch::FileObservation::bytes)
                    .is_some()
                    && !self
                        .all_tabs()
                        .any(|tab| tab.path.as_deref() == Some(path.as_path()))
            })
            .cloned()
            .collect::<Vec<_>>();
        if appeared.is_empty() {
            return changed_paths;
        }

        let mut followed = Vec::new();
        for old_path in vanished {
            // A dirty buffer has unsaved work whose content no longer matches
            // anything on disk; leave it flagged as deleted.
            let Some(expected) = self
                .all_tabs()
                .find(|tab| tab.path.as_deref() == Some(old_path.as_path()) && !tab.is_dirty)
                .map(|tab| tab.snapshot.text.clone())
            else {
                continue;
            };
            let Some(new_path) = appeared.iter().find(|candidate| {
                !followed.iter().any(|(_, taken)| taken == *candidate)
                    && contents
                        .get(*candidate)
                        .and_then(file_watch::FileObservation::bytes)
                        .is_some_and(|bytes| String::from_utf8_lossy(bytes) == expected)
            }) else {
                continue;
            };
            followed.push((old_path, new_path.clone()));
        }

        if followed.is_empty() {
            return changed_paths;
        }
        for (old_path, new_path) in &followed {
            self.rewrite_open_tab_paths_after_move(old_path, new_path);
        }
        session_store::persist_session(self);
        changed_paths
            .into_iter()
            .filter(|path| !followed.iter().any(|(old_path, _)| old_path == path))
            .collect()
    }

    pub(crate) fn handle_fs_events(&mut self, changed_paths: &[PathBuf], cx: &mut Context<Self>) {
        let changed_paths = changed_paths.to_vec();
        let root = self.sidebar_root.clone();
        if changed_paths.is_empty()
            || file_watch::operation_suppressed("Refresh changed files", &root)
        {
            return;
        }
        let mut paths = changed_paths.iter().cloned().collect::<HashSet<_>>();
        paths.extend(
            self.all_tabs()
                .filter_map(|tab| tab.path.as_ref())
                .filter(|tab_path| changed_paths.iter().any(|path| tab_path.starts_with(path)))
                .cloned(),
        );
        cx.spawn(async move |this, cx| {
            let observed =
                crate::platform::fs_task::run("Refresh changed files", root.clone(), move || {
                    file_watch::observe_paths(paths)
                })
                .await;
            this.update(cx, |editor, cx| {
                if editor.sidebar_root != root {
                    return;
                }
                match observed {
                    Ok(contents) => {
                        if let Some((path, file_watch::FileObservation::Unavailable(error))) =
                            contents.iter().find(|(_, observation)| {
                                matches!(observation, file_watch::FileObservation::Unavailable(_))
                            })
                        {
                            editor.notify_fs_error(
                                "Refresh changed files",
                                &root,
                                format!("{}: {error}", path.display()),
                                cx,
                            );
                        }
                        editor.handle_fs_events_with_structure_hint(
                            &changed_paths,
                            false,
                            &contents,
                            cx,
                        );
                    }
                    Err(error) => editor.notify_fs_error("Refresh changed files", &root, error, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    fn handle_fs_events_with_structure_hint(
        &mut self,
        changed_paths: &[PathBuf],
        structure_changed: bool,
        contents: &HashMap<PathBuf, file_watch::FileObservation>,
        cx: &mut Context<Self>,
    ) {
        let mut changed_paths_in_workspace = Vec::new();
        let mut seen_paths_in_workspace = HashSet::new();
        for path in changed_paths.iter().map(PathBuf::as_path) {
            if self.sidebar_root.as_os_str().is_empty() || !path.starts_with(&self.sidebar_root) {
                continue;
            }
            if self.is_internal_temp_change_path(path) {
                continue;
            }
            if self.path_contains_ignored_workspace_component(path) {
                continue;
            }
            let owned_path = path.to_path_buf();
            if seen_paths_in_workspace.insert(owned_path.clone()) {
                changed_paths_in_workspace.push(owned_path);
            }
        }

        // Explicitly opened documents also include paths outside the workspace
        // and paths excluded from sidebar indexing.
        let mut changed_paths_for_tabs = changed_paths_in_workspace.clone();
        for path in changed_paths.iter().map(PathBuf::as_path) {
            if self.is_internal_temp_change_path(path) {
                continue;
            }
            let is_open = self.all_tabs().any(|tab| {
                tab.path
                    .as_ref()
                    .is_some_and(|tab_path| tab_path.starts_with(path))
            });
            if is_open && seen_paths_in_workspace.insert(path.to_path_buf()) {
                changed_paths_for_tabs.push(path.to_path_buf());
            }
        }

        if changed_paths_for_tabs.is_empty() {
            if structure_changed && !changed_paths_in_workspace.is_empty() {
                self.invalidate_sidebar_filter_index();
                self.ensure_sidebar_filter_current(cx);
            }
            return;
        }

        changed_paths_for_tabs = self.follow_external_tab_renames(changed_paths_for_tabs, contents);

        let current_file_hit = self.current_file_path.as_ref().is_some_and(|current_path| {
            changed_paths_in_workspace
                .iter()
                .any(|path| path == current_path || current_path.starts_with(path))
        });
        let mut needs_notify = false;
        if !changed_paths_in_workspace.is_empty() {
            self.mark_sidebar_dir_file_counts_dirty(
                changed_paths_in_workspace
                    .iter()
                    .flat_map(|path| [Some(path.clone()), path.parent().map(Path::to_path_buf)])
                    .flatten(),
            );
            if structure_changed
                || changed_paths_in_workspace.iter().any(|path| {
                    !matches!(
                        contents.get(path),
                        Some(file_watch::FileObservation::File(_))
                    )
                })
            {
                self.invalidate_sidebar_items_cache();
            } else {
                self.refresh_file_list_content_paths(&changed_paths_in_workspace, cx);
            }
            self.mark_workspace_search_index_dirty(&changed_paths_in_workspace);
            needs_notify = true;
        }
        if current_file_hit {
            self.invalidate_info_panel_cache();
            needs_notify = true;
        }

        // Apply external file changes to every pane's tabs (marking deleted
        // files and reloading clean buffers).
        for pane_id in self.pane_ids() {
            let pane_notified = self.with_pane(pane_id, |this| {
                let mut needs_notify = false;
                let mut active_tab_needs_reload = false;
                let active_tab_id = this.active_tab_id.clone();

                for tab in &mut this.tabs {
                    if let Some(ref tab_path) = tab.path {
                        let path_changed = changed_paths_for_tabs
                            .iter()
                            .any(|path| path == tab_path || tab_path.starts_with(path));
                        if path_changed {
                            let Some(exists) = contents
                                .get(tab_path)
                                .and_then(file_watch::FileObservation::exists)
                            else {
                                continue;
                            };
                            if !exists {
                                if !tab.is_deleted {
                                    tab.is_deleted = true;
                                    needs_notify = true;
                                    active_tab_needs_reload |=
                                        active_tab_id.as_deref() == Some(tab.id.as_str());
                                }
                            } else {
                                if tab.is_deleted {
                                    tab.is_deleted = false;
                                    needs_notify = true;
                                    active_tab_needs_reload |=
                                        active_tab_id.as_deref() == Some(tab.id.as_str());
                                }
                                if !tab.is_dirty {
                                    if matches!(tab.file_kind, Some(FileKind::Pdf)) {
                                        if let Some(view) = this.pdf_views.get(&tab.id).cloned() {
                                            view.update(cx, |view, cx| {
                                                view.reload(
                                                    tab_path.clone(),
                                                    &this.theme,
                                                    this.ui_language,
                                                    cx,
                                                )
                                            });
                                        }
                                        needs_notify = true;
                                        continue;
                                    }
                                    if !tab
                                        .file_kind
                                        .as_ref()
                                        .is_some_and(FileKind::supports_text_buffer)
                                    {
                                        continue;
                                    }
                                    if let Some(bytes) = contents
                                        .get(tab_path)
                                        .and_then(file_watch::FileObservation::bytes)
                                    {
                                        let new_text = String::from_utf8_lossy(bytes).into_owned();
                                        if file_watch::refresh_clean_snapshot(
                                            &mut tab.snapshot,
                                            tab.is_dirty,
                                            new_text,
                                        ) {
                                            tab.heading_title_cache.get_mut().take();
                                            tab.history.saved_text =
                                                Some(tab.snapshot.text.clone());
                                            needs_notify = true;
                                            active_tab_needs_reload |=
                                                active_tab_id.as_deref() == Some(tab.id.as_str());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Reload the active tab's buffer if it was externally modified
                if active_tab_needs_reload {
                    if let Some(ref active_id) = this.active_tab_id {
                        if let Some(tab) = this.tabs.iter().find(|t| &t.id == active_id) {
                            if !tab.is_dirty && !tab.is_deleted {
                                let snapshot = tab.snapshot.clone();
                                this.discard_history_transaction();
                                if let Some(index) = this.active_tab_index() {
                                    this.tabs[index].history.clear_entries();
                                }
                                this.buffer = crate::buffer::Buffer::from_text(&snapshot.text);
                                this.cursor.offset = snapshot.cursor_offset.min(this.buffer.len());
                                this.cursor.anchor = snapshot.cursor_anchor.min(this.buffer.len());
                                this.reset_cursor_visual_targeting();
                                this.reparse();
                            }
                        }
                    }
                }

                needs_notify
            });
            needs_notify |= pane_notified;
        }

        if needs_notify {
            cx.notify();
        }
    }

    // ── Dialog ──────────────────────────────────────────────────────

    pub(crate) fn show_dialog(&mut self, dialog: Dialog, cx: &mut Context<Self>) {
        self.close_preview_overlay();
        if self.context_menu.is_some() {
            self.close_context_menu_immediately(cx);
        }
        self.dialog = Some(dialog);
        cx.notify();
    }

    fn restore_dialog_focus_later(&self, cx: &mut Context<Self>) {
        let Some(window) = self.presentation_window else {
            return;
        };
        let editor = cx.entity().downgrade();
        cx.defer(move |cx| {
            let Some(editor) = editor.upgrade() else {
                return;
            };
            if editor.read(cx).dialog.is_some()
                || !cx
                    .windows()
                    .iter()
                    .any(|open| open.window_id() == window.window_id())
            {
                return;
            }
            if let Err(error) = window.update(cx, |_, window, cx| {
                editor.update(cx, |editor, _| editor.dialog_focus.leave(window));
            }) {
                eprintln!("Failed to restore dialog focus: {error:#}");
            }
        });
    }

    pub(super) fn restore_previous_focus_later(
        &self,
        previous: Option<gpui::WeakFocusHandle>,
        cx: &mut Context<Self>,
    ) {
        let Some(window) = self.presentation_window else {
            return;
        };
        let editor = cx.entity().downgrade();
        cx.defer(move |cx| {
            let Some(editor) = editor.upgrade() else {
                return;
            };
            if editor.read(cx).dialog.is_some()
                || editor.read(cx).context_menu_takes_focus()
                || !cx
                    .windows()
                    .iter()
                    .any(|open| open.window_id() == window.window_id())
            {
                return;
            }
            let _ = window.update(cx, |_, window, cx| {
                if let Some(focus) = previous.as_ref().and_then(gpui::WeakFocusHandle::upgrade) {
                    window.focus(&focus);
                } else {
                    window.focus(&editor.read(cx).focus_handle);
                }
            });
        });
    }

    fn navigate_dialog_focus(&self, forward: bool, window: &mut gpui::Window) {
        let Some(dialog) = &self.dialog else {
            return;
        };
        self.dialog_focus
            .navigate(&dialog.focusable_buttons(), forward, window);
    }

    pub(crate) fn toggle_line_diff_hunk(&mut self, hunk_index: usize, cx: &mut Context<Self>) {
        if self.active_tab_is_read_only() {
            return;
        }
        let Some(hunk) = self.line_diff.hunks.get(hunk_index) else {
            return;
        };
        if hunk.kind == line_diff::LineDiffKind::Added {
            return;
        }
        let saved_lines = hunk.saved_lines.clone();
        let current_start = hunk.current_lines.start;
        if self.line_diff_reveal_started.is_some() {
            self.update_line_diff_reveal(std::time::Instant::now());
        }
        let Some(hunk_index) = self.line_diff.hunks.iter().position(|hunk| {
            hunk.saved_lines == saved_lines && hunk.current_lines.start == current_start
        }) else {
            return;
        };
        let hunk = &self.line_diff.hunks[hunk_index];
        let was_expanded = hunk.expanded;
        let expanded = !was_expanded || self.line_diff_reveal_target == 0.0;
        // Keep closing rows alive until both layout and paint reach zero.
        if !was_expanded {
            self.line_diff.toggle_expanded(hunk_index);
            self.line_diff_reveal_progress = 0.0;
        }
        if expanded {
            self.line_diff_comparison = self
                .active_tab_index()
                .and_then(|index| self.tabs[index].history.saved_text.as_deref())
                .map(|saved| {
                    line_diff::LineDiffComparison::new(
                        saved,
                        self.buffer.text(),
                        self.line_diff.hunks[hunk_index].clone(),
                    )
                });
            let cursor_line = self.cursor_line();
            if let Some(comparison) = &mut self.line_diff_comparison {
                comparison.cursor_entered = comparison.contains_line(cursor_line);
            }
        } else {
            self.line_diff_comparison = None;
        }
        self.line_diff_reveal_from = self.line_diff_reveal_progress;
        self.line_diff_reveal_target = if expanded { 1.0 } else { 0.0 };
        self.line_diff_reveal_started = (self.animations_enabled()
            && !self.styles.line_diff.reveal_duration.is_zero())
        .then(std::time::Instant::now);
        if self.line_diff_reveal_started.is_none() {
            self.update_line_diff_reveal(std::time::Instant::now());
        }
        self.line_diff_selection = None;
        self.line_diff_selection_dragging = false;
        self.preserve_scroll_for_fold_change();
        self.minimap_state.clear_snapshot();
        self.table_cursor_paint_bounds = None;
        self.painted_ime_caret = None;
        self.invalidate_line_geometry_cache();
        self.layout_dirty = true;
        cx.notify();
    }

    fn update_line_diff_reveal(&mut self, now: std::time::Instant) -> bool {
        let fraction = line_diff::preview_reveal_progress(
            self.line_diff_reveal_started,
            self.styles
                .ui
                .spec
                .motion_duration(self.styles.line_diff.reveal_duration),
            now,
        );
        let progress = self.line_diff_reveal_from
            + (self.line_diff_reveal_target - self.line_diff_reveal_from) * fraction;
        if self.line_diff_reveal_progress != progress {
            self.line_diff_reveal_progress = progress;
            self.invalidate_line_geometry_cache();
        }
        if fraction < 1.0 {
            return true;
        }
        self.line_diff_reveal_started = None;
        if self.line_diff_reveal_target == 0.0
            && self.line_diff.hunks.iter().any(|hunk| hunk.expanded)
        {
            let saved = self
                .active_tab_index()
                .and_then(|index| self.tabs[index].history.saved_text.as_deref());
            self.line_diff = line_diff::TextLineDiff::from_saved_text(saved, self.buffer.text());
            self.line_diff_preview_visual_rows.get_mut().clear();
            self.line_diff_preview_data.get_mut().clear();
        }
        false
    }

    pub(crate) fn restore_line_diff_hunk(&mut self, hunk_index: usize, cx: &mut Context<Self>) {
        if self.active_tab_is_read_only() {
            return;
        }
        let Some(index) = self.active_tab_index() else {
            return;
        };
        let Some(saved_text) = self.tabs[index].history.saved_text.as_deref() else {
            self.notify_error(self.t(TextKey::RestoreUnavailable).to_string(), cx);
            return;
        };
        let Some(range) = self
            .line_diff
            .current_byte_range(self.buffer.text(), hunk_index)
        else {
            self.notify_error(self.t(TextKey::RestoreUnavailable).to_string(), cx);
            return;
        };
        let Some(replacement) =
            self.line_diff
                .replacement_for_hunk(saved_text, self.buffer.text(), hunk_index)
        else {
            self.notify_error(self.t(TextKey::RestoreUnavailable).to_string(), cx);
            return;
        };
        self.checkpoint();
        self.queue_non_markdown_line_display_transfer(&range, &replacement);
        self.buffer.replace(range.clone(), &replacement);
        let inserted_end = range.start + replacement.len();
        let map_offset = |offset: usize| {
            if offset <= range.start {
                offset
            } else if offset >= range.end {
                offset
                    .saturating_sub(range.end - range.start)
                    .saturating_add(replacement.len())
            } else {
                inserted_end
            }
        };
        self.cursor.offset = self
            .buffer
            .clamp_grapheme_offset(map_offset(self.cursor.offset));
        self.cursor.anchor = self
            .buffer
            .clamp_grapheme_offset(map_offset(self.cursor.anchor));
        for cursor in &mut self.extra_cursors {
            cursor.offset = self.buffer.clamp_grapheme_offset(map_offset(cursor.offset));
            cursor.anchor = self.buffer.clamp_grapheme_offset(map_offset(cursor.anchor));
        }
        self.clear_marked_ranges();
        self.line_diff_comparison = None;
        self.commit_history_transaction();
        self.refresh_line_diff();
        self.reparse();
        session_store::persist_session(self);
        self.schedule_temp_save_for_active_tab(cx);
        self.schedule_auto_save_for_active_tab(cx);
        cx.notify();
    }

    pub(crate) fn line_diff_preview_lines(
        &self,
        line: usize,
        trailing: bool,
    ) -> Vec<line_diff::LineDiffPreviewLine> {
        let Some(hunk_index) = self.line_diff_preview_hunk_index(line, trailing) else {
            return Vec::new();
        };
        if let Some(lines) = self.line_diff_preview_data.borrow().get(&hunk_index) {
            return lines.clone();
        }
        let saved_text = self
            .active_tab_index()
            .and_then(|index| self.tabs.get(index))
            .and_then(|tab| tab.history.saved_text.as_deref());
        saved_text.map_or_else(Vec::new, |saved| {
            let mut lines = self
                .line_diff
                .expanded_saved_preview_lines(saved, hunk_index);
            if self.line_diff.hunks[hunk_index].kind == line_diff::LineDiffKind::Modified {
                let current = self
                    .line_diff
                    .current_comparison_text(self.buffer.text(), hunk_index);
                let old = lines
                    .iter()
                    .map(|line| line.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                let changes = line_diff::inline_text_changes(&old, &current);
                let mut offset = 0;
                for line in &mut lines {
                    let end = offset + line.text.len();
                    line.changes = changes
                        .iter()
                        .filter_map(|change| {
                            let start = change.saved_range.start.max(offset);
                            let stop = change.saved_range.end.min(end);
                            (start <= stop).then(|| line_diff::InlineDiffChange {
                                saved_range: start - offset..stop - offset,
                                current_range: change.current_range.clone(),
                                kind: change.kind,
                            })
                        })
                        .collect();
                    offset = end + 1;
                }
            }
            lines
        })
    }

    pub(crate) fn line_diff_preview_row_count(&self, line: usize, trailing: bool) -> usize {
        self.line_diff_preview_hunk_index(line, trailing)
            .map(|hunk_index| {
                self.line_diff_preview_visual_rows
                    .borrow()
                    .get(&hunk_index)
                    .copied()
                    .unwrap_or(self.line_diff.hunks[hunk_index].saved_lines.len().max(1))
            })
            .unwrap_or_default()
    }

    pub(crate) fn line_diff_preview_hunk_index(
        &self,
        line: usize,
        trailing: bool,
    ) -> Option<usize> {
        self.line_diff.preview_hunk_index(line, trailing)
    }

    pub(crate) fn dismiss_dialog(&mut self, cx: &mut Context<Self>) {
        self.workspace_close = None;
        self.dialog = None;
        self.restore_dialog_focus_later(cx);
        self.pending_close_tab_ids.clear();
        self.restore_tab_after_close(cx);
        cx.notify();
    }

    pub(crate) fn confirm_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        self.restore_dialog_focus_later(cx);
        match dialog.action {
            DialogAction::CloseTabUnsaved { tab_id } => {
                if self.approve_workspace_tab_close(&tab_id, cx) {
                    return;
                }
                let found = self
                    .all_tabs_mut()
                    .find(|t| t.id == tab_id)
                    .map(|tab| tab.is_dirty = false)
                    .is_some();
                if found {
                    self.close_tab(&tab_id, cx);
                }
            }
            DialogAction::CloseRunningTerminal { tab_id } => {
                self.close_tab(&tab_id, cx);
            }
            DialogAction::SaveAndCloseTab { .. } => {
                // Save action is handled separately via save_dialog
            }
            DialogAction::DeletePath { path } => {
                self.delete_path(path, cx);
            }
            DialogAction::DeletePaths { paths } => {
                self.delete_paths_to_trash(&paths, cx);
            }
            DialogAction::DeleteResources {
                resources,
                generation,
            } => {
                if resources
                    .iter()
                    .all(|resource| self.validate_resource_menu(resource, generation, cx))
                {
                    self.trash_resource_paths(resources, cx);
                }
            }
            DialogAction::RebindRemote { generation } => self.confirm_remote_rebind(generation, cx),
            DialogAction::InstallUpdate { update } => {
                self.install_update(update);
            }
            DialogAction::FormatWholeDocument => {
                self.format_whole_markdown_document(cx);
            }
            DialogAction::DismissOnly => {}
        }
        // A queued close may already be asking about the next tab; returning to
        // the original tab now would hide the tab that dialog refers to.
        if self.dialog.is_none() {
            self.restore_tab_after_close(cx);
        }
        cx.notify();
    }

    pub(crate) fn save_and_close_dialog(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        self.restore_dialog_focus_later(cx);
        match dialog.action {
            DialogAction::CloseTabUnsaved { ref tab_id }
            | DialogAction::SaveAndCloseTab { ref tab_id } => {
                let tab_id = tab_id.clone();
                let remote_tab = self
                    .all_tabs()
                    .find(|tab| tab.id == tab_id && tab.is_remote)
                    .map(|tab| {
                        (
                            tab.remote_binding_lost,
                            tab.remote.as_ref().and_then(|state| state.resource.clone()),
                            tab.title.clone(),
                        )
                    });
                if let Some((binding_lost, resource, title)) = remote_tab {
                    if binding_lost || self.remote_workspace.is_none() {
                        self.workspace_close = None;
                        self.pending_close_tab_ids.clear();
                        self.notify_error(
                            crate::i18n::remote_text(self.ui_language, "remote_binding_lost"),
                            cx,
                        );
                        self.restore_tab_after_close(cx);
                        return;
                    }
                    let root = &self.remote_workspace.as_ref().unwrap().root.path;
                    let initial = if let Some(resource) = resource.as_ref() {
                        remote::remote_utf8_path(&resource.path).map(str::to_string)
                    } else {
                        remote::remote_utf8_path(root)
                            .map(|root| format!("{}/{}.md", root.trim_end_matches('/'), title))
                    };
                    let Some(initial) = initial else {
                        self.workspace_close = None;
                        self.pending_close_tab_ids.clear();
                        self.notify_error(
                            crate::i18n::remote_text(self.ui_language, "directory_response_error"),
                            cx,
                        );
                        self.restore_tab_after_close(cx);
                        return;
                    };
                    self.open_remote_path_picker(
                        remote::RemoteInputMode::SaveAs(tab_id, true, self.remote_generation),
                        initial,
                        window,
                        cx,
                    );
                    return;
                }
                let Some(owner) = self.pane_id_for_tab(&tab_id) else {
                    self.pending_close_tab_ids.clear();
                    self.restore_tab_after_close(cx);
                    cx.notify();
                    return;
                };
                let payload = self.with_pane(owner, |editor| {
                    editor.commit_history_transaction();
                    let index = editor.tabs.iter().position(|tab| tab.id == tab_id)?;
                    let snapshot = if editor.active_tab_id.as_deref() == Some(&tab_id) {
                        editor.current_snapshot()
                    } else {
                        editor.tabs[index].snapshot.clone()
                    };
                    let tab = &editor.tabs[index];
                    let text = snapshot.text.clone();
                    Some((
                        tab.path.clone(),
                        snapshot,
                        text,
                        format!("{}.md", tab.title),
                    ))
                });
                let Some((original_path, snapshot, text, default_name)) = payload else {
                    self.pending_close_tab_ids.clear();
                    let path = self
                        .all_tabs()
                        .find(|tab| tab.id == tab_id)
                        .and_then(|tab| tab.path.clone())
                        .unwrap_or_else(|| PathBuf::from(&tab_id));
                    self.notify_document_save_failed(
                        &tab_id,
                        &path,
                        &std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            crate::i18n::runtime::RuntimeText::DocumentUnavailable.to_string(),
                        ),
                        cx,
                    );
                    self.restore_tab_after_close(cx);
                    return;
                };
                #[cfg(not(target_os = "macos"))]
                let title = self.t(crate::i18n::TextKey::SaveFileDialog).to_string();
                cx.spawn(async move |this, cx| {
                    let path = if let Some(path) = original_path.clone() {
                        path
                    } else {
                        #[cfg(target_os = "macos")]
                        let maybe_path = match this.update(cx, |_, cx| {
                            cx.prompt_for_new_path(
                                &std::env::home_dir().unwrap_or_default(),
                                Some(&default_name),
                            )
                        }) {
                            Ok(receiver) => receiver.await.ok().and_then(Result::ok).flatten(),
                            Err(_) => None,
                        };
                        #[cfg(not(target_os = "macos"))]
                        let maybe_path = cx
                            .background_executor()
                            .spawn(async move {
                                helpers::save_file_blocking(&default_name, &title, None)
                            })
                            .await;
                        let Some(path) = maybe_path else {
                            this.update(cx, |editor, cx| {
                                editor.workspace_close = None;
                                editor.pending_close_tab_ids.clear();
                                editor.persist_recovery_for_tab(&tab_id);
                                editor.restore_tab_after_close(cx);
                                cx.notify();
                            })
                            .ok();
                            return;
                        };
                        path
                    };
                    let save = this.update(cx, |_, _| file_ops::DocumentSave::new(path.clone()));
                    let Ok(save) = save else { return };
                    let token = save.clone();
                    let saved_text = text.clone();
                    let result = crate::platform::fs_task::run_write(
                        "save and close",
                        path.clone(),
                        move || save.write(text.as_bytes()),
                    )
                    .await;
                    token.observe_result(&result);
                    this.update(cx, |editor, cx| {
                        if !token.is_latest() || matches!(result, Ok(false)) {
                            editor.workspace_close = None;
                            editor.pending_close_tab_ids.clear();
                            editor.persist_recovery_for_tab(&tab_id);
                            editor.restore_tab_after_close(cx);
                            cx.notify();
                            return;
                        }
                        if let Err(error) = result {
                            editor.workspace_close = None;
                            editor.pending_close_tab_ids.clear();
                            editor.notify_document_save_failed(&tab_id, &path, &error, cx);
                            editor.restore_tab_after_close(cx);
                            cx.notify();
                            return;
                        }
                        let Some(owner) = editor.pane_id_for_tab(&tab_id) else {
                            editor.pending_close_tab_ids.clear();
                            editor.restore_tab_after_close(cx);
                            cx.notify();
                            return;
                        };
                        let unchanged = editor.with_pane(owner, |editor| {
                            let Some(index) = editor.tabs.iter().position(|tab| tab.id == tab_id)
                            else {
                                return false;
                            };
                            if editor.tabs[index].path != original_path {
                                return false;
                            }
                            let unchanged = if editor.active_tab_id.as_deref() == Some(&tab_id) {
                                editor.buffer.text() == saved_text
                            } else {
                                editor.tabs[index].snapshot.text == saved_text
                            };
                            if original_path.is_none() {
                                editor.tabs[index].path = Some(path.clone());
                                editor.tabs[index].title = Self::title_for_path(&path);
                                if editor.active_tab_id.as_deref() == Some(&tab_id) {
                                    editor.current_file_path = Some(path.clone());
                                }
                            }
                            editor.tabs[index].history.saved_text = Some(saved_text.clone());
                            editor.refresh_line_diff();
                            if !unchanged {
                                editor.workspace_close = None;
                                editor.tabs[index].is_dirty = true;
                                return false;
                            }
                            editor.tabs[index].is_dirty = false;
                            editor.tabs[index].set_snapshot(snapshot.clone());
                            editor.clear_temp_file_for_tab(&tab_id);
                            editor.persist_saved_tab_history(&tab_id, &path, &snapshot, cx);
                            true
                        });
                        if !unchanged {
                            editor.pending_close_tab_ids.clear();
                            editor.persist_recovery_for_tab(&tab_id);
                            editor.restore_tab_after_close(cx);
                            cx.notify();
                            return;
                        }
                        editor.close_tab(&tab_id, cx);
                    })
                    .ok();
                })
                .detach();
            }
            DialogAction::DeletePath { .. }
            | DialogAction::DeletePaths { .. }
            | DialogAction::DeleteResources { .. }
            | DialogAction::RebindRemote { .. }
            | DialogAction::InstallUpdate { .. }
            | DialogAction::FormatWholeDocument
            | DialogAction::CloseRunningTerminal { .. } => {
                // No save action for delete
            }
            DialogAction::DismissOnly => {
                // Informational dialog; save action is not applicable.
            }
        }
        cx.notify();
    }

    fn show_save_before_import_dialog(&mut self, cx: &mut Context<Self>) {
        self.show_dialog(
            Dialog {
                title: self
                    .t(crate::i18n::TextKey::SaveCurrentFileFirstTitle)
                    .to_string(),
                message: self
                    .t(crate::i18n::TextKey::SaveCurrentFileFirstMessage)
                    .to_string(),
                save_label: None,
                confirm_label: self.t(crate::i18n::TextKey::Acknowledge).to_string(),
                cancel_label: self.t(crate::i18n::TextKey::Cancel).to_string(),
                is_danger: false,
                action: DialogAction::DismissOnly,
            },
            cx,
        );
    }

    fn insert_pasted_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let normalized = normalize_pasted_newlines(text);
        let selection = self.cursor.selection_range();
        let pasted_cell_text = (!self.has_extra_cursors())
            .then(|| self.table_edit_cell_range(&selection))
            .flatten()
            .map(|_| markdown_table_cell_from_paste(&normalized));
        let markdown_table = if pasted_cell_text.is_none()
            && self.active_tab_is_markdown()
            && self.table_source.is_none()
        {
            markdown_table_from_tsv(&normalized)
        } else {
            None
        };
        let text = pasted_cell_text
            .as_deref()
            .or(markdown_table.as_deref())
            .unwrap_or(&normalized);
        if text.contains('\n') {
            self.skip_folded_anchor_for_line_break();
        }
        let selection = self.cursor.selection_range();
        self.capture_typing_scroll_guard();
        self.checkpoint();
        if self.has_extra_cursors() {
            self.multi_cursor_insert(text);
        } else {
            if self.table_source.is_some() {
                self.queue_non_markdown_line_display_transfer(&selection, text);
            }
            self.cursor.insert(&mut self.buffer, text);
        }
        self.reparse();
        self.scroll_to_cursor();
        self.pause_blinking(cx);
    }

    fn active_tab_is_blank_untitled_text_editor(&self) -> bool {
        let Some(index) = self.active_tab_index() else {
            return false;
        };
        let Some(tab) = self.tabs.get(index) else {
            return false;
        };
        tab.kind == TabKind::Editor
            && tab.path.is_none()
            && tab
                .file_kind
                .as_ref()
                .is_some_and(FileKind::supports_text_buffer)
            && self.buffer.text().is_empty()
            && !self.cursor.has_selection()
            && !self.has_extra_cursors()
    }

    fn apply_pasted_text_file_kind_to_active_tab(&mut self, file_kind: FileKind) {
        let Some(index) = self.active_tab_index() else {
            return;
        };
        let is_code_or_text = matches!(file_kind, FileKind::Code { .. } | FileKind::Text);
        self.active_file_kind_cache = Some(file_kind.clone());
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.file_kind = Some(file_kind);
            if is_code_or_text {
                tab.editor_left_aligned = true;
            }
        }
        if is_code_or_text {
            self.editor_left_aligned = true;
        }
        self.layout_dirty = true;
        session_store::persist_session(self);
    }

    fn import_clipboard_resources(
        &mut self,
        item: &ClipboardItem,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<ClipboardPasteOutcome> {
        let mut images: Vec<_> = item
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                ClipboardEntry::Image(image) => Some(image.clone()),
                _ => None,
            })
            .collect();

        if images.len() > 1 {
            images.sort_by_key(|image| match image.format {
                gpui::ImageFormat::Png => 0,
                gpui::ImageFormat::Jpeg => 1,
                gpui::ImageFormat::Webp => 2,
                gpui::ImageFormat::Gif => 3,
                gpui::ImageFormat::Bmp => 4,
                gpui::ImageFormat::Tiff => 5,
                gpui::ImageFormat::Svg => 6,
            });
            images.truncate(1);
        }

        let mut file_paths = item
            .text()
            .map(|text| parse_file_urls_from_text(&text))
            .unwrap_or_default();
        file_paths.extend(crate::platform::clipboard::file_paths());
        if images.is_empty() && file_paths.is_empty() {
            return Ok(ClipboardPasteOutcome::NotHandled);
        }

        if self
            .active_tab_index()
            .is_some_and(|index| self.tabs[index].is_remote)
        {
            self.import_remote_attachments(images, file_paths, cx);
            return Ok(ClipboardPasteOutcome::Consumed);
        }
        let Some(current_file) = self.current_file_path.clone() else {
            self.show_save_before_import_dialog(cx);
            return Ok(ClipboardPasteOutcome::Consumed);
        };
        let policy = self.app_settings.attachment_policy();
        let bookmark = self
            .app_settings
            .attachment_external_folder_bookmark
            .clone();
        let source_context = navigation_io::DocumentContext::capture(self);
        let fallback_text = item.text();
        let workspace_root = self.sidebar_root.clone();
        let pane_id = self.current_pane_id();
        let tab_id = self.active_tab_id.clone();
        let cursor_offset = self.cursor.offset;

        cx.spawn(async move |this, cx| {
            let result = crate::platform::fs_task::run_anyhow(
                "import clipboard resources",
                current_file.clone(),
                move || {
                    navigation_io::import_resources(
                        policy,
                        &bookmark,
                        &workspace_root,
                        &current_file,
                        images,
                        file_paths,
                    )
                },
            )
            .await;
            this.update(cx, |editor, cx| {
                editor.with_pane_if_alive(pane_id, |editor| match result {
                    Ok(Some(insertion)) if !insertion.is_empty() => {
                        if source_context.is_current(editor)
                            && editor.active_tab_id == tab_id
                            && editor.cursor.offset == cursor_offset
                        {
                            if editor.table_boundary_caret.is_some()
                                && !editor.insert_line_at_table_boundary(cx)
                            {
                                return;
                            }
                            editor.insert_pasted_text(&insertion, cx);
                        }
                    }
                    Ok(None) => {
                        if source_context.is_current(editor)
                            && editor.active_tab_id == tab_id
                            && editor.cursor.offset == cursor_offset
                            && let Some(text) = fallback_text.as_deref()
                        {
                            editor.insert_pasted_text(text, cx);
                        }
                    }
                    Ok(Some(_)) => {}
                    Err(error) => {
                        let message = format!("{}: {error}", editor.t(TextKey::OperationFailed));
                        editor.notify_error(message, cx);
                    }
                });
            })
            .ok();
        })
        .detach();
        Ok(ClipboardPasteOutcome::Consumed)
    }

    pub(crate) fn import_external_paths_as_attachments(
        &mut self,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) {
        if self
            .active_tab_index()
            .is_some_and(|index| self.tabs[index].is_remote)
        {
            self.import_remote_attachments(Vec::new(), paths.to_vec(), cx);
            return;
        }
        if !self.active_tab_is_markdown() {
            self.open_external_paths_in_tabs(paths, cx);
            return;
        }
        let (markdown_paths, attachment_paths) = split_external_paths(paths);
        if attachment_paths.is_empty() {
            self.open_external_paths_in_tabs(&markdown_paths, cx);
            return;
        }
        if !self.begin_content_edit(cx) {
            self.open_external_paths_in_tabs(paths, cx);
            return;
        }
        let Some(current_file) = self.current_file_path.as_deref() else {
            self.show_save_before_import_dialog(cx);
            return;
        };
        let current_file = current_file.to_path_buf();
        let workspace_root = self.sidebar_root.clone();
        let policy = self.app_settings.attachment_policy();
        let bookmark = self
            .app_settings
            .attachment_external_folder_bookmark
            .clone();
        let source_context = navigation_io::DocumentContext::capture(self);
        let tab_id = self.active_tab_id.clone();
        let pane_id = self.current_pane_id();
        let cursor_offset = self.cursor.offset;
        cx.spawn(async move |this, cx| {
            let result = crate::platform::fs_task::run_anyhow(
                "import dropped attachments",
                current_file.clone(),
                move || {
                    navigation_io::import_resources(
                        policy,
                        &bookmark,
                        &workspace_root,
                        &current_file,
                        Vec::new(),
                        attachment_paths,
                    )
                    .map(Option::unwrap_or_default)
                },
            )
            .await;
            this.update(cx, |editor, cx| {
                editor.with_pane_if_alive(pane_id, |editor| match result {
                    Ok(insertion) if !insertion.is_empty() => {
                        if source_context.is_current(editor)
                            && editor.active_tab_id == tab_id
                            && editor.cursor.offset == cursor_offset
                        {
                            editor.insert_pasted_text(&insertion, cx);
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        let message = format!("{}: {error}", editor.t(TextKey::OperationFailed));
                        editor.notify_error(message, cx);
                    }
                });
                if editor.focused_pane_id == pane_id && source_context.is_current(editor) {
                    editor.open_external_paths_in_tabs(&markdown_paths, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn capture_workspace_rewrite_context(
        &self,
    ) -> Option<attachments::WorkspaceRewriteContext> {
        None
    }

    pub(crate) fn apply_workspace_link_rewrites(
        &mut self,
        context: Option<attachments::WorkspaceRewriteContext>,
        mappings: &[attachments::PathMapping],
        cx: &mut Context<Self>,
    ) {
        let Some(context) = context else {
            return;
        };
        let rewrites = context.plan(mappings, &self.app_settings.attachment_policy());
        let mut active_changed = false;
        let mut changed = false;
        for rewrite in rewrites {
            let open_tab_index = self.tabs.iter().position(|tab| {
                tab.kind == TabKind::Editor
                    && tab.path.as_deref() == Some(rewrite.new_path.as_path())
            });
            let is_dirty = open_tab_index.is_some_and(|index| self.tabs[index].is_dirty);
            if !is_dirty
                && let Err(error) =
                    attachments::write_text_atomically(&rewrite.new_path, &rewrite.text)
            {
                let message = format!("{}: {error}", self.t(TextKey::FileOperationFailed));
                self.notify_error(message, cx);
                continue;
            }

            if let Some(index) = open_tab_index {
                self.tabs[index].set_snapshot_text(rewrite.text.clone());
                self.tabs[index].snapshot.cursor_offset = self.tabs[index]
                    .snapshot
                    .cursor_offset
                    .min(rewrite.text.len());
                self.tabs[index].snapshot.cursor_anchor = self.tabs[index]
                    .snapshot
                    .cursor_anchor
                    .min(rewrite.text.len());
                if self.active_tab_id.as_deref() == Some(self.tabs[index].id.as_str()) {
                    self.commit_history_transaction();
                    self.checkpoint();
                    let old_len = self.buffer.len();
                    self.buffer.replace(0..old_len, &rewrite.text);
                    self.cursor.offset = self.cursor.offset.min(self.buffer.len());
                    self.cursor.anchor = self.cursor.anchor.min(self.buffer.len());
                    for cursor in &mut self.extra_cursors {
                        cursor.offset = cursor.offset.min(self.buffer.len());
                        cursor.anchor = cursor.anchor.min(self.buffer.len());
                    }
                    self.commit_history_transaction();
                    active_changed = true;
                }
            }
            changed = true;
        }

        if active_changed {
            self.reparse();
        }
        if changed {
            self.invalidate_info_panel_cache();
            session_store::persist_session(self);
            cx.notify();
        }
    }

    fn cursor_states_with_primary_flag(&self) -> Vec<(Cursor, bool)> {
        let mut states = Vec::with_capacity(1 + self.extra_cursors.len());
        states.push((self.cursor, true));
        states.extend(
            self.extra_cursors
                .iter()
                .copied()
                .map(|cursor| (cursor, false)),
        );
        states
    }

    fn restore_cursor_states(&mut self, states: Vec<(Cursor, bool)>) {
        self.extra_cursors.clear();
        for (cursor, is_primary) in states {
            if is_primary {
                self.cursor = cursor;
            } else {
                self.extra_cursors.push(cursor);
            }
        }
        self.dedup_cursors();
    }

    fn adjust_offset_for_line_prefix_change(
        offset: usize,
        line_start: usize,
        removed: usize,
        inserted: usize,
    ) -> usize {
        if offset < line_start {
            return offset;
        }

        let removed_end = line_start.saturating_add(removed);
        if offset <= line_start {
            return line_start.saturating_add(inserted);
        }
        if removed > 0 && offset <= removed_end {
            return line_start.saturating_add(inserted);
        }

        if inserted >= removed {
            offset.saturating_add(inserted - removed)
        } else {
            offset.saturating_sub(removed - inserted)
        }
    }

    fn line_span_for_range(&self, range: Range<usize>) -> (usize, usize) {
        let (start_line, _) = self.buffer.offset_to_line_col(range.start);
        let end_anchor = range
            .end
            .saturating_sub(usize::from(range.end > range.start));
        let (end_line, _) = self.buffer.offset_to_line_col(end_anchor);
        (start_line, end_line)
    }

    fn unordered_list_display_marker_for_line(&self, line_content: &str) -> &'static str {
        let leading_ws = line_content.len() - line_content.trim_start_matches([' ', '\t']).len();
        let marker_cycle = &self.styles.editor.editor_unordered_list_marker_cycle;
        let level = leading_ws / 2;
        marker_cycle[level % marker_cycle.len()]
    }

    pub(crate) fn apply_list_display_styles(
        &self,
        _line_content: &str,
        decoration: &LineDecoration,
        _display_text: &mut String,
        prefix_collapsed: bool,
    ) {
        if !prefix_collapsed || decoration.block_type != BlockType::UnorderedList {
            return;
        }
    }

    fn resolved_list_indent_widths(&self, line_indices: &[usize]) -> Vec<(usize, usize)> {
        let mut current_width = 2;
        let mut resolved = Vec::with_capacity(line_indices.len());

        for &line in line_indices {
            if let Some(width) = self.list_indent_width_for_line(line) {
                current_width = width;
            }
            resolved.push((line, current_width));
        }

        resolved
    }

    pub(crate) fn collect_line_indices_for_block_indent(&self) -> (Vec<usize>, bool, bool) {
        let mut lines = Vec::new();
        let mut has_selection = false;
        let mut has_list_line = false;

        for (offset, anchor) in self.all_cursor_ranges() {
            let range = offset.min(anchor)..offset.max(anchor);
            if range.is_empty() {
                let line = self.buffer.offset_to_line_col(offset).0;
                if self.active_tab_is_non_markdown_text() || self.source_mode {
                    lines.push(line);
                    has_list_line |= self.list_indent_width_for_line(line).is_some();
                } else if self.list_indent_width_for_line(line).is_some() {
                    lines.push(line);
                    has_list_line = true;
                }
                continue;
            }

            has_selection = true;
            let (start_line, end_line) = self.line_span_for_range(range);
            for line in start_line..=end_line {
                has_list_line |= self.list_indent_width_for_line(line).is_some();
                lines.push(line);
            }
        }

        lines.sort_unstable();
        lines.dedup();
        (lines, has_selection, has_list_line)
    }

    /// Offset a line's indentation starts at: after any `>` prefix, so indenting
    /// a quoted list moves the list rather than the quote.
    fn line_indent_start(&self, line: usize) -> usize {
        if self.active_tab_is_non_markdown_text() {
            return self.buffer.line_start(line);
        }
        let quote_len = markdown::blockquote_prefix_len(self.buffer.line_content(line));
        self.buffer.line_start(line) + quote_len
    }

    /// Indent spaces available to strip from `line`, capped at `max_spaces`.
    fn leading_indent_spaces(&self, line: usize, max_spaces: usize) -> usize {
        let content = self.buffer.line_content(line);
        content[markdown::blockquote_prefix_len(content)..]
            .bytes()
            .take(max_spaces)
            .take_while(|&byte| byte == b' ')
            .count()
    }

    pub(crate) fn indent_line_indices(&mut self, line_indices: &[usize], spaces: &str) {
        if line_indices.is_empty() || spaces.is_empty() {
            return;
        }

        let folded = self.active_tab_is_non_markdown_text().then(|| {
            let edits = line_indices
                .iter()
                .map(|&line| {
                    let start = self.buffer.line_start(line);
                    (start..start, spaces.len())
                })
                .collect::<Vec<_>>();
            (self.snapshot_folded_anchor_offsets(), edits)
        });
        let inserted = spaces.len();
        let mut cursor_states = self.cursor_states_with_primary_flag();
        for &line in line_indices {
            let indent_start = self.line_indent_start(line);
            self.buffer.insert(indent_start, spaces);
            for (cursor, _) in &mut cursor_states {
                cursor.offset = Self::adjust_offset_for_line_prefix_change(
                    cursor.offset,
                    indent_start,
                    0,
                    inserted,
                )
                .min(self.buffer.len());
                cursor.anchor = Self::adjust_offset_for_line_prefix_change(
                    cursor.anchor,
                    indent_start,
                    0,
                    inserted,
                )
                .min(self.buffer.len());
            }
        }

        self.restore_cursor_states(cursor_states);
        if let Some((anchors, edits)) = folded {
            self.pending_line_display_transfer = None;
            self.remap_folded_anchor_offsets(anchors, &edits);
        }
        self.reparse();
        self.scroll_to_cursor();
    }

    pub(crate) fn indent_line_indices_with_widths(&mut self, line_widths: &[(usize, usize)]) {
        if line_widths.is_empty() {
            return;
        }

        let mut cursor_states = self.cursor_states_with_primary_flag();
        for &(line, width) in line_widths {
            if width == 0 {
                continue;
            }

            let indent_start = self.line_indent_start(line);
            let spaces = " ".repeat(width);
            self.buffer.insert(indent_start, &spaces);
            for (cursor, _) in &mut cursor_states {
                cursor.offset = Self::adjust_offset_for_line_prefix_change(
                    cursor.offset,
                    indent_start,
                    0,
                    width,
                )
                .min(self.buffer.len());
                cursor.anchor = Self::adjust_offset_for_line_prefix_change(
                    cursor.anchor,
                    indent_start,
                    0,
                    width,
                )
                .min(self.buffer.len());
            }
        }

        self.restore_cursor_states(cursor_states);
        self.reparse();
        self.scroll_to_cursor();
    }

    pub(crate) fn unindent_line_indices(&mut self, line_indices: &[usize], max_spaces: usize) {
        if line_indices.is_empty() || max_spaces == 0 {
            return;
        }

        let folded = self.active_tab_is_non_markdown_text().then(|| {
            let edits = line_indices
                .iter()
                .filter_map(|&line| {
                    let start = self.buffer.line_start(line);
                    let strip = code_commands::code_unindent_width(
                        self.buffer.line_content(line),
                        max_spaces,
                    );
                    (strip > 0).then_some((start..start + strip, 0))
                })
                .collect::<Vec<_>>();
            (self.snapshot_folded_anchor_offsets(), edits)
        });
        let mut cursor_states = self.cursor_states_with_primary_flag();
        for &line in line_indices {
            let strip = if self.active_tab_is_non_markdown_text() {
                code_commands::code_unindent_width(self.buffer.line_content(line), max_spaces)
            } else {
                self.leading_indent_spaces(line, max_spaces)
            };
            if strip == 0 {
                continue;
            }

            let indent_start = self.line_indent_start(line);
            self.buffer.replace(indent_start..indent_start + strip, "");
            for (cursor, _) in &mut cursor_states {
                cursor.offset = Self::adjust_offset_for_line_prefix_change(
                    cursor.offset,
                    indent_start,
                    strip,
                    0,
                )
                .min(self.buffer.len());
                cursor.anchor = Self::adjust_offset_for_line_prefix_change(
                    cursor.anchor,
                    indent_start,
                    strip,
                    0,
                )
                .min(self.buffer.len());
            }
        }

        self.restore_cursor_states(cursor_states);
        if let Some((anchors, edits)) = folded {
            self.pending_line_display_transfer = None;
            self.remap_folded_anchor_offsets(anchors, &edits);
        }
        self.reparse();
        self.scroll_to_cursor();
    }

    pub(crate) fn unindent_line_indices_with_widths(&mut self, line_widths: &[(usize, usize)]) {
        if line_widths.is_empty() {
            return;
        }

        let mut cursor_states = self.cursor_states_with_primary_flag();
        for &(line, width) in line_widths {
            if width == 0 {
                continue;
            }

            let strip = self.leading_indent_spaces(line, width);
            if strip == 0 {
                continue;
            }

            let indent_start = self.line_indent_start(line);
            self.buffer.replace(indent_start..indent_start + strip, "");
            for (cursor, _) in &mut cursor_states {
                cursor.offset = Self::adjust_offset_for_line_prefix_change(
                    cursor.offset,
                    indent_start,
                    strip,
                    0,
                )
                .min(self.buffer.len());
                cursor.anchor = Self::adjust_offset_for_line_prefix_change(
                    cursor.anchor,
                    indent_start,
                    strip,
                    0,
                )
                .min(self.buffer.len());
            }
        }

        self.restore_cursor_states(cursor_states);
        self.reparse();
        self.scroll_to_cursor();
    }

    fn rich_text_wrapped_selection_text(&self, range: Range<usize>) -> String {
        let raw = self.buffer.text()[range.clone()].to_string();
        if self.source_mode || !self.active_tab_uses_markdown_editor() {
            return raw;
        }
        let (start_line, _) = self.buffer.offset_to_line_col(range.start);
        let (end_line, _) = self.buffer.offset_to_line_col(range.end);
        if start_line != end_line {
            return raw;
        }
        let Some(dec) = self.decorations.get(start_line) else {
            return raw;
        };
        let line_start = self.buffer.line_start(start_line);
        let rel_start = range.start.saturating_sub(line_start);
        let rel_end = range.end.saturating_sub(line_start);
        let line_text = self.buffer.line_content(start_line);
        let mut prefix = String::new();
        let mut suffix = String::new();
        for span in &dec.inline_spans {
            if rel_start < span.range.start || rel_end > span.range.end {
                continue;
            }
            if rel_start == span.range.start && rel_end == span.range.end {
                continue;
            }
            let (open, close) = match span.kind {
                crate::markdown::InlineKind::Bold => ("**", "**"),
                crate::markdown::InlineKind::Italic => ("*", "*"),
                crate::markdown::InlineKind::InlineCode => ("`", "`"),
                crate::markdown::InlineKind::Strikethrough => ("~~", "~~"),
                crate::markdown::InlineKind::Underline => ("<u>", "</u>"),
                _ => continue,
            };
            let _ = line_text;
            prefix.push_str(open);
            suffix.insert_str(0, close);
        }
        if prefix.is_empty() && suffix.is_empty() {
            raw
        } else {
            format!("{prefix}{raw}{suffix}")
        }
    }

    fn multi_cursor_selected_texts(&self) -> Vec<String> {
        self.cursor_states_with_primary_flag()
            .into_iter()
            .filter_map(|(cursor, _)| {
                let range = cursor.selection_range();
                (!range.is_empty()).then(|| self.rich_text_wrapped_selection_text(range))
            })
            .collect()
    }

    fn apply_multi_cursor_paste_segments(&mut self, segments: &[String]) {
        if self.source_mode {
            self.apply_source_paste_segments(segments);
            return;
        }
        if self.active_tab_is_non_markdown_text() {
            let plans = source_input::segmented_insert_plans(
                &self.buffer,
                self.cursor_states_with_primary_flag(),
                segments,
            )
            .into_iter()
            .map(|(plan, primary)| {
                (
                    table_cell_list_edit::Edit::new(plan.range, plan.text),
                    primary,
                )
            })
            .collect();
            self.pending_line_display_transfer = None;
            self.apply_table_aware_cursor_plans(plans);
            return;
        }
        let cursor_states = self.cursor_states_with_primary_flag();
        if cursor_states.len() != segments.len() {
            return;
        }

        let mut edits = Vec::with_capacity(cursor_states.len());
        let mut resolved: Vec<_> = cursor_states
            .into_iter()
            .zip(segments.iter().cloned())
            .map(|((cursor, is_primary), text)| (cursor, is_primary, text))
            .collect();
        resolved.sort_by(|left, right| {
            let left_start = left.0.selection_range().start;
            let right_start = right.0.selection_range().start;
            right_start.cmp(&left_start)
        });

        for (cursor, is_primary, text) in resolved {
            let range = cursor.selection_range();
            let start = range.start;
            let replaced_len = range.end.saturating_sub(range.start);
            self.buffer.replace(range, &text);
            edits.push(MultiCursorResolvedEdit {
                start,
                cursor_after: start + text.len(),
                delta: text.len() as isize - replaced_len as isize,
                is_primary,
                ordered_list_update: None,
            });
        }

        self.apply_multi_cursor_resolved_edits(edits);
    }

    /// Any overlay that owns the pointer while it is open, so window-level
    /// capture handlers must not act on what is painted underneath it.
    pub(crate) fn modal_overlay_is_open(&self) -> bool {
        self.context_menu.is_some()
            || self.dialog.is_some()
            || self.remote_input.is_some()
            || self.settings_font_picker.is_some()
            || self.quick_open_visible
            || self.command_palette_visible
            || self.language_picker_visible
    }

    pub(crate) fn render_dialog(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        use gpui::{CursorStyle, FontWeight, MouseButton, SharedString, div, prelude::*, px};

        let ds = &self.styles.dialog;
        let backdrop_color = ds.dialog_backdrop_color;

        let Some(ref dialog) = self.dialog else {
            return div().into_any_element();
        };

        let confirm_label = SharedString::from(dialog.confirm_label.clone());
        let cancel_label = SharedString::from(dialog.cancel_label.clone());
        let has_cancel = !dialog.cancel_label.is_empty();
        let save_label = dialog
            .save_label
            .as_ref()
            .map(|s| SharedString::from(s.clone()));
        let has_save = save_label.is_some();
        self.context_menu_focus.leave(window);
        self.dialog_focus.enter(
            &dialog.focusable_buttons(),
            if has_cancel { 0 } else { 1 },
            window,
            cx,
        );
        let save_btn_bg = ds.dialog_btn_primary_bg;
        let save_btn_text = ds.dialog_btn_primary_text_color;
        let secondary_bg = ds.dialog_btn_secondary_bg;
        let secondary_text = ds.dialog_btn_secondary_text_color;

        div()
            .absolute()
            .left(px(0.0))
            .top(px(0.0))
            .w_full()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(backdrop_color)
            .cursor(CursorStyle::Arrow)
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .on_mouse_move(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .on_scroll_wheel(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .child(
                crate::ui::surface::surface(&self.styles.dialog_surface(), 1.0)
                    .w(px(self.scaled(self.styles.dialog_width())))
                    .px(px(self.scaled(ds.dialog_padding_x_px)))
                    .py(px(self.scaled(ds.dialog_padding_y_px)))
                    .flex()
                    .flex_col()
                    .gap(px(self.scaled(ds.dialog_gap_px)))
                    .child(
                        div()
                            .text_size(px(self.scaled(ds.dialog_title_font_size_px)))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ds.dialog_title_text_color)
                            .child(SharedString::from(dialog.title.clone())),
                    )
                    .child(
                        div()
                            .id("dialog-message")
                            .max_h(px(self.scaled(320.0)))
                            .overflow_y_scroll()
                            .text_size(px(self.scaled(ds.dialog_message_font_size_px)))
                            .text_color(ds.dialog_message_text_color)
                            .child(SharedString::from(dialog.message.clone())),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(self.scaled(ds.dialog_btn_gap_px)))
                            .when(has_cancel, |this| {
                                this.child(
                                    crate::ui::button::button(
                                        "dialog-cancel",
                                        self.styles.dialog_button(
                                            secondary_bg,
                                            secondary_text,
                                            ds.dialog_btn_secondary_hover_bg,
                                        ),
                                        Default::default(),
                                        self.ui_scale,
                                    )
                                    .track_focus(self.dialog_focus.handle(0))
                                    .child(cancel_label)
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.dismiss_dialog(cx);
                                        },
                                    )),
                                )
                            })
                            .child(
                                crate::ui::button::button(
                                    "dialog-confirm",
                                    self.styles.dialog_button(
                                        secondary_bg,
                                        secondary_text,
                                        ds.dialog_btn_secondary_hover_bg,
                                    ),
                                    Default::default(),
                                    self.ui_scale,
                                )
                                .track_focus(self.dialog_focus.handle(1))
                                .child(confirm_label)
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.confirm_dialog(cx);
                                    },
                                )),
                            )
                            .when(has_save, |this| {
                                this.child(
                                    crate::ui::button::button(
                                        "dialog-save",
                                        self.styles.dialog_button(
                                            save_btn_bg,
                                            save_btn_text,
                                            ds.dialog_btn_primary_hover_bg,
                                        ),
                                        Default::default(),
                                        self.ui_scale,
                                    )
                                    .track_focus(self.dialog_focus.handle(2))
                                    .child(save_label.unwrap_or_default())
                                    .on_click(cx.listener(
                                        |this, _, window, cx| {
                                            this.save_and_close_dialog(window, cx);
                                        },
                                    )),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    // ── Cursor blink ────────────────────────────────────────────────

    pub(crate) fn next_blink_epoch(&mut self) -> usize {
        self.blink_epoch += 1;
        self.blink_epoch
    }

    pub(crate) fn start_blinking(&mut self, cx: &mut Context<Self>) {
        self.cursor_opacity = self.styles.cursor.cursor_opacity_max;
        let epoch = self.next_blink_epoch();
        self.schedule_blink(epoch, self.styles.cursor.blink_visible_duration(), cx);
    }

    #[cfg(test)]
    fn next_cursor_blink_opacity(current: f32, min: f32, max: f32) -> f32 {
        if current > min { min } else { max }
    }

    pub(crate) fn schedule_blink(&self, epoch: usize, delay: Duration, cx: &mut Context<Self>) {
        if !self.cursor_blink_allowed {
            return;
        }
        let transparent_dur = self.styles.cursor.blink_transparent_duration();
        let visible_dur = self.styles.cursor.blink_visible_duration();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |this, cx| {
                if this.blink_epoch != epoch || !this.cursor_blink_allowed {
                    return;
                }
                this.cursor_opacity = this.styles.cursor.next_opacity(this.cursor_opacity);
                let next_delay = if this.cursor_opacity <= this.styles.cursor.cursor_opacity_min {
                    transparent_dur
                } else {
                    visible_dur
                };
                cx.notify();
                this.schedule_blink(epoch, next_delay, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Starts or stops the caret animation as the caret becomes (in)visible,
    /// so an unfocused window costs nothing.
    pub(crate) fn sync_cursor_blink_allowed(&mut self, allowed: bool, cx: &mut Context<Self>) {
        if self.cursor_blink_allowed == allowed {
            return;
        }
        self.cursor_blink_allowed = allowed;
        if allowed {
            self.start_blinking(cx);
        } else {
            self.next_blink_epoch();
            self.cursor_opacity = self.styles.cursor.cursor_opacity_max;
        }
    }

    pub(crate) fn pause_cursor_blinking(&mut self, cx: &mut Context<Self>) {
        self.sync_line_diff_comparison_cursor(cx);
        self.minimap_state.clear_snapshot();
        self.reconcile_folded_cursors();
        self.schedule_fold_ime_cancellation(cx);
        self.sync_front_matter_group_focus();
        self.cursor_opacity = self.styles.cursor.cursor_opacity_max;
        let epoch = self.next_blink_epoch();
        cx.notify();
        self.schedule_blink(epoch, self.styles.cursor.blink_pause_delay(), cx);
    }

    pub(crate) fn pause_blinking(&mut self, cx: &mut Context<Self>) {
        self.format_table_source_after_edit();
        self.commit_history_transaction();
        self.schedule_temp_save_for_active_tab(cx);
        self.schedule_auto_save_for_active_tab(cx);
        self.pause_cursor_blinking(cx);
    }

    // ── Shared utilities ────────────────────────────────────────────

    pub(crate) fn reparse(&mut self) {
        self.reparse_with_source_context(false);
    }

    pub(crate) fn refresh_line_diff(&mut self) {
        self.line_diff_dirty = true;
        self.refresh_line_diff_if_needed();
    }

    fn sync_line_diff_comparison_cursor(&mut self, cx: &mut Context<Self>) {
        let cursor_line = self.cursor_line();
        let old_selection = self.line_diff_selection.is_some();
        let Some(comparison) = &mut self.line_diff_comparison else {
            return;
        };
        if old_selection || comparison.contains_line(cursor_line) {
            comparison.cursor_entered = true;
        } else if comparison.cursor_entered
            && let Some(index) = self.line_diff.hunks.iter().position(|hunk| hunk.expanded)
        {
            self.toggle_line_diff_hunk(index, cx);
        }
    }

    fn refresh_line_diff_if_needed(&mut self) {
        let active_tab_id = self.active_tab_id.clone();
        if !self.line_diff_dirty && self.line_diff_tab_id == active_tab_id {
            return;
        }
        let mut diff = self
            .active_tab_index()
            .and_then(|index| self.tabs.get(index))
            .filter(|tab| {
                tab.kind == TabKind::Editor
                    && tab
                        .file_kind
                        .as_ref()
                        .is_some_and(FileKind::supports_text_buffer)
            })
            .map(|tab| {
                line_diff::TextLineDiff::from_saved_text(
                    tab.history.saved_text.as_deref(),
                    self.buffer.text(),
                )
            })
            .unwrap_or_default();
        let saved = self
            .active_tab_index()
            .and_then(|index| self.tabs[index].history.saved_text.as_deref());
        if self.line_diff_tab_id != active_tab_id
            || self
                .line_diff_comparison
                .as_ref()
                .is_some_and(|comparison| saved != Some(comparison.saved_text.as_str()))
        {
            self.line_diff_comparison = None;
        }
        let retained_index = self
            .line_diff_comparison
            .as_mut()
            .map(|comparison| comparison.update(self.buffer.text(), &mut diff));
        if let Some(index) = retained_index
            && let Some(selection) = &mut self.line_diff_selection
        {
            selection.hunk_index = index;
        }
        self.line_diff = diff;
        self.line_diff_areas.clear();
        self.line_diff_restore_areas.clear();
        self.line_diff_selection_layouts.clear();
        if retained_index.is_none() {
            self.line_diff_reveal_started = None;
            self.line_diff_reveal_progress = 1.0;
            self.line_diff_reveal_from = 0.0;
            self.line_diff_reveal_target = 1.0;
            self.line_diff_selection = None;
            self.line_diff_selection_dragging = false;
        }
        self.line_diff_hovered_hunk = None;
        self.line_diff_preview_visual_rows.get_mut().clear();
        self.line_diff_preview_data.get_mut().clear();
        self.line_diff_tab_id = active_tab_id;
        self.line_diff_dirty = false;
    }

    /// Only validated Source batches may retain the scanner prefix without a
    /// presentation transfer. Other buffer replacements still clear it safely.
    pub(super) fn reparse_with_source_context(&mut self, preserve_source_context: bool) {
        self.refresh_line_diff_if_needed();
        if let Some(index) = self.active_tab_index() {
            self.tabs[index].heading_title_cache.get_mut().take();
        }
        self.minimap_state.clear_snapshot();
        self.clear_occurrence_reveal();
        self.document_mode_scroll_anchor = None;
        self.fold_scroll_guard = None;
        let search_presentation_was_active =
            self.search_visible && self.search_current_index.is_some();
        self.front_matter_columns = None;
        self.reconcile_table_source_edits();
        self.reset_table_handles();
        self.table_cursor_paint_bounds = None;
        if self
            .table_source
            .as_ref()
            .is_some_and(|source| !source.valid_for(&self.buffer))
        {
            self.table_source = None;
            self.pending_line_display_transfer = None;
            self.clear_active_tab_layout_cache();
        }
        if self
            .pending_code_fence
            .as_ref()
            .is_some_and(|(line, text)| {
                *line >= self.buffer.line_count() || self.buffer.line_content(*line) != text
            })
        {
            self.pending_code_fence = None;
        }
        self.line_drag = None;
        self.line_drag_scroll_task = None;
        self.line_drop_flash = None;
        self.line_drop_flash_task = None;
        let reparse_started = Instant::now();
        let file_kind = self
            .active_file_kind()
            .unwrap_or(&FileKind::Markdown)
            .clone();
        let canonical_source = self
            .source_syntax_context
            .get_mut()
            .markdown_decorations
            .take();
        let source_presentation = if self.source_mode && file_kind.is_markdown() {
            Some(canonical_source.map_or_else(Vec::new, |canonical| {
                std::mem::replace(&mut self.decorations, canonical)
            }))
        } else {
            if file_kind.is_markdown()
                && let Some(canonical) = canonical_source
            {
                // Lazy chunks remain parsed when leaving Source. Restore their
                // rich metadata too, not just the newly parsed viewport rows.
                self.decorations = canonical;
            }
            None
        };
        let mut source_parsed_range = 0..self.buffer.line_count();
        let pending_line_display_transfer = self.pending_line_display_transfer.take();
        // A decoration fallback may replace every row without invalidating an indexable local edit.
        let preserve_outline = file_kind.is_markdown()
            && (self.source_mode || self.uses_lazy_markdown_decorations())
            && pending_line_display_transfer.is_some();
        let preserved_outline_index = if preserve_outline {
            self.markdown_outline_index.get_mut().take()
        } else {
            None
        };
        let preserved_outline_task = if preserve_outline {
            self.markdown_outline_build_task.take()
        } else {
            None
        };
        if pending_line_display_transfer.is_none() && !preserve_source_context {
            self.source_syntax_context.get_mut().clear();
        }
        let source_projection_transfer = source_presentation.as_ref().and_then(|_| {
            pending_line_display_transfer
                .as_ref()
                .map(|transfer| PendingLineDisplayTransfer {
                    cached_lines: Vec::new(),
                    folded_anchor_offsets: Vec::new(),
                    folded_image_anchor_offsets: Vec::new(),
                    fit_width_image_anchor_offsets: Vec::new(),
                    ..*transfer
                })
        });
        if let Some(transfer) = pending_line_display_transfer.as_ref() {
            self.remap_folded_lines_after_transfer(transfer);
            self.remap_outline_positions_after_transfer(transfer);
        }
        let stable_layout_candidates = pending_line_display_transfer
            .as_ref()
            .filter(|_| file_kind.is_markdown())
            .map(|transfer| {
                transfer
                    .cached_lines
                    .iter()
                    .enumerate()
                    .filter_map(|(line, info)| {
                        if info.is_none()
                            || (transfer.start_line..transfer.old_end_line_exclusive)
                                .contains(&line)
                        {
                            return None;
                        }
                        let context = stable_markdown_layout_context(&self.decorations, line)?;
                        let new_line = shift_line_after_transfer(
                            line,
                            transfer.start_line,
                            transfer.old_end_line_exclusive,
                            transfer.new_end_line_exclusive,
                        );
                        Some((line, new_line, context))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let stable_preview_layout_candidates = pending_line_display_transfer
            .as_ref()
            .filter(|_| file_kind.is_markdown())
            .map(|transfer| {
                transfer
                    .cached_lines
                    .iter()
                    .enumerate()
                    .filter_map(|(old_line, info)| {
                        if info.is_none()
                            || (transfer.start_line..transfer.old_end_line_exclusive)
                                .contains(&old_line)
                        {
                            return None;
                        }
                        let new_line = shift_line_after_transfer(
                            old_line,
                            transfer.start_line,
                            transfer.old_end_line_exclusive,
                            transfer.new_end_line_exclusive,
                        );
                        if !(transfer.dirty_start_line..transfer.dirty_end_line_exclusive)
                            .contains(&new_line)
                        {
                            return None;
                        }
                        let decoration = self.decorations.get(old_line)?;
                        decoration.block_preview.as_ref()?;
                        Some((old_line, new_line, decoration.clone()))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let generated_preview_edit_range = pending_line_display_transfer.as_ref().map(|transfer| {
            transfer.start_line
                ..transfer
                    .old_end_line_exclusive
                    .max(transfer.new_end_line_exclusive)
        });
        let generated_preview_was_affected =
            generated_preview_edit_range.as_ref().is_some_and(|range| {
                generated_preview_content_in_range(&self.decorations, range.clone())
            });
        if let Some(transfer) = pending_line_display_transfer.as_ref() {
            self.shift_active_code_block_display_overrides(transfer);
        }
        if self.uses_sparse_line_geometry()
            && let Some(transfer) = pending_line_display_transfer.as_ref()
        {
            let old_line_count = transfer
                .old_end_line_exclusive
                .saturating_sub(transfer.start_line);
            let new_line_count = transfer
                .new_end_line_exclusive
                .saturating_sub(transfer.start_line);
            if old_line_count != new_line_count {
                self.line_geometry_cache.borrow_mut().sparse.splice_lines(
                    transfer.start_line,
                    transfer.old_end_line_exclusive,
                    transfer.new_end_line_exclusive,
                    self.buffer.line_count(),
                    self.line_height_for_block(&BlockType::Normal) as f64,
                );
            }
        }
        // A parser fallback can discard syntax caches, not the mapped height estimates.
        let preserved_sparse_geometry = (self.uses_sparse_line_geometry()
            && pending_line_display_transfer.is_some())
        .then(|| std::mem::take(&mut self.line_geometry_cache.borrow_mut().sparse));
        // Take (don't just clear) the current shaping cache. When a transfer is
        // applied below it is restored from the transfer's own snapshot; when no
        // transfer exists we restore this snapshot as-is if the line count is
        // unchanged, so reparses triggered without a queued transfer (e.g. the
        // second reparse after ordered-list renumbering) do not force the next
        // prepaint to re-shape the entire document.
        let preserved_line_display_info = self.take_line_display_info();
        // Equal-length edits invalidate search offsets too. Never let a sliced
        // scan resume at its old suffix after this document has changed.
        self.cancel_search_scan();
        self.search_matches.clear();
        self.search_current_index = None;
        self.workspace_search_highlight_path = None;
        self.workspace_search_highlight_ranges.clear();
        self.workspace_search_highlight_current_index = None;
        let decorations_started = Instant::now();
        if file_kind.is_markdown() && self.table_source.is_some() {
            self.lazy_markdown_decorations = None;
            let decorations = self
                .table_source
                .as_ref()
                .unwrap()
                .decorations(&self.buffer);
            self.set_decorations(decorations);
        } else if file_kind.is_markdown()
            && let Some((line, _)) = &self.pending_code_fence
        {
            self.set_decorations(markdown::parse_decorations_with_pending_fence(
                self.buffer.text(),
                *line,
            ));
        } else {
            // Unified decoration pipeline for markdown / text / code tabs:
            // apply the cheapest sound incremental strategy for the queued
            // edit, falling back to a full parse via
            // `parse_decorations_for_file_kind` (the single full-parse entry
            // point for every file kind).
            let incremental_applied = match (&file_kind, pending_line_display_transfer.as_ref()) {
                (FileKind::Code { .. } | FileKind::Text, Some(transfer)) => {
                    let code_language = match &file_kind {
                        FileKind::Code { language } => Some(language.as_str()),
                        _ => None,
                    };
                    transfer.apply_plain_decoration_transfer(&mut self.decorations, code_language);
                    self.invalidate_line_geometry_cache();
                    true
                }
                (FileKind::Markdown, Some(transfer))
                    if transfer.markdown_plain_decoration_transfer =>
                {
                    transfer.apply_plain_decoration_transfer(&mut self.decorations, None);
                    if let Some(lazy) = self.lazy_markdown_decorations.as_mut() {
                        if lazy.line_count != self.buffer.line_count() {
                            lazy.resize_after_structural_edit(
                                self.buffer.line_count(),
                                transfer.start_line,
                                transfer.old_end_line_exclusive,
                                transfer.new_end_line_exclusive,
                            );
                        }
                        lazy.invalidate_range(
                            transfer.dirty_start_line..transfer.dirty_end_line_exclusive,
                        );
                    }
                    source_parsed_range = transfer.start_line..transfer.new_end_line_exclusive;
                    self.invalidate_line_geometry_cache();
                    true
                }
                (FileKind::Markdown, Some(transfer)) => {
                    if !self.uses_lazy_markdown_decorations()
                        && let Ok(parsed_range) =
                            self.try_incremental_markdown_decorations(transfer)
                    {
                        source_parsed_range = parsed_range;
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            };
            if !incremental_applied {
                let force_full_markdown_reparse = pending_line_display_transfer
                    .as_ref()
                    .is_some_and(|transfer| transfer.force_full_markdown_reparse);
                if file_kind.is_markdown()
                    && should_use_lazy_markdown_reparse(
                        self.buffer.line_count(),
                        force_full_markdown_reparse,
                    )
                {
                    let cursor_line = self.cursor_line();
                    let parse_range = pending_line_display_transfer
                        .as_ref()
                        .map(|transfer| {
                            transfer.dirty_start_line
                                ..transfer
                                    .dirty_end_line_exclusive
                                    .max(transfer.dirty_start_line + 1)
                        })
                        .unwrap_or_else(|| {
                            cursor_line.saturating_sub(LARGE_MARKDOWN_CHUNK_LINES)
                                ..cursor_line.saturating_add(LARGE_MARKDOWN_CHUNK_LINES + 1)
                        });
                    if self.lazy_markdown_decorations.is_none()
                        || pending_line_display_transfer.is_none()
                    {
                        // Without an edit mapping, even equal line counts cannot
                        // prove that cached chunks or fence spans still belong here.
                        self.reset_lazy_markdown_decorations();
                    } else if self.decorations.len() != self.buffer.line_count()
                        && let Some(transfer) = pending_line_display_transfer.as_ref()
                    {
                        transfer.apply_plain_decoration_transfer(&mut self.decorations, None);
                        if let Some(lazy) = self.lazy_markdown_decorations.as_mut() {
                            lazy.resize_after_structural_edit(
                                self.buffer.line_count(),
                                transfer.start_line,
                                transfer.old_end_line_exclusive,
                                transfer.new_end_line_exclusive,
                            );
                        }
                    }
                    if let Some(lazy) = self.lazy_markdown_decorations.as_mut() {
                        lazy.invalidate_range(parse_range.clone());
                    }
                    source_parsed_range = self
                        .ensure_lazy_markdown_decorations(parse_range)
                        .unwrap_or(0..0);
                } else {
                    self.set_decorations(parse_decorations_for_file_kind(
                        self.buffer.text(),
                        &file_kind,
                    ));
                    if file_kind.is_markdown()
                        && self.buffer.line_count() >= LARGE_MARKDOWN_MIN_LINES
                    {
                        self.lazy_markdown_decorations = Some(LazyMarkdownDecorations {
                            line_count: self.buffer.line_count(),
                            parsed_chunks: vec![
                                true;
                                self.buffer
                                    .line_count()
                                    .div_ceil(LARGE_MARKDOWN_CHUNK_LINES)
                            ],
                            fenced_code_spans: None,
                        });
                    }
                }
            }
        }
        if let Some(geometry) = preserved_sparse_geometry {
            self.line_geometry_cache.borrow_mut().sparse = geometry;
            self.invalidate_line_geometry_cache();
        }
        if file_kind.is_markdown() {
            fold::decorate_empty_front_matter(&self.buffer, &mut self.decorations);
        }
        let outline_started = Instant::now();
        if let Some(index) = preserved_outline_index {
            *self.markdown_outline_index.get_mut() = Some(index);
        }
        if let Some(task) = preserved_outline_task {
            self.markdown_outline_build_task = Some(task);
        }
        if file_kind.is_markdown() && (self.source_mode || self.uses_lazy_markdown_decorations()) {
            self.markdown_outline_epoch = self.markdown_outline_epoch.wrapping_add(1);
            self.outline_headings_cache_dirty.set(true);
            if let Some(transfer) = pending_line_display_transfer.as_ref() {
                if let Some(index) = self.markdown_outline_index.borrow_mut().as_mut() {
                    index.update_after_edit(
                        &self.buffer,
                        transfer.start_line,
                        transfer.old_end_line_exclusive,
                        transfer.new_end_line_exclusive,
                    );
                }
            } else {
                self.markdown_outline_index.borrow_mut().take();
                self.markdown_outline_build_task = None;
            }
            self.invalidate_outline_layout_cache();
        }
        let line_display_started = Instant::now();
        // Restore the per-line shaping cache from the queued transfer whenever one
        // exists. For markdown this now also applies on the full-parse path: the
        // decorations are re-parsed for correctness, but unchanged lines outside
        // the computed dirty range keep their cached shaping, so the next prepaint
        // stays windowed instead of re-shaping the entire document on every
        // keystroke. Edits with non-local effects (reference/footnote definitions,
        // fence toggles) do not queue a transfer and still fall back to a full
        // re-layout.
        if let Some(mut transfer) = pending_line_display_transfer {
            let mut retained = stable_layout_candidates
                .into_iter()
                .filter_map(|(old_line, new_line, context)| {
                    if stable_markdown_layout_context(&self.decorations, new_line).as_ref()
                        != Some(&context)
                    {
                        return None;
                    }
                    transfer
                        .cached_lines
                        .get_mut(old_line)?
                        .take()
                        .map(|info| (new_line, info))
                })
                .collect::<Vec<_>>();
            retained.extend(stable_preview_layout_candidates.into_iter().filter_map(
                |(old_line, new_line, decoration)| {
                    if !stable_preview_layout_context(
                        &decoration,
                        self.decorations.get(new_line)?,
                        old_line,
                        new_line,
                    ) {
                        return None;
                    }
                    transfer
                        .cached_lines
                        .get_mut(old_line)?
                        .take()
                        .map(|info| (new_line, info))
                },
            ));
            let mut layout = transfer.apply(self.buffer.line_count());
            restore_stable_layout_lines(&mut layout, retained);
            self.set_line_display_info(layout);
        } else if preserved_line_display_info.len() == self.buffer.line_count()
            && !preserved_line_display_info.is_empty()
        {
            // No transfer was queued, but the edit that triggered this reparse
            // (typically in-place ordered-list renumbering) did not change the
            // line count. Reuse the prior shaping cache so the next prepaint
            // stays windowed; the visible lines are re-shaped each frame anyway,
            // and any offscreen line whose decoration changed converges when it
            // next scrolls into view.
            self.set_line_display_info(preserved_line_display_info);
        }
        if search_presentation_was_active {
            // Search expansion belongs to the old source snapshot. Transferred
            // offscreen layouts must not retain its source maps or row heights.
            self.invalidate_search_presentation();
        }
        if let Some(previous) = source_presentation {
            // All geometry and paint consumers see the same projection; only the
            // parser uses canonical rich-block metadata, never a whole-frame clone.
            let presentation = source_markdown_presentation(
                previous,
                &self.decorations,
                source_projection_transfer.as_ref(),
                source_parsed_range,
            );
            self.source_syntax_context.get_mut().markdown_decorations =
                Some(std::mem::replace(&mut self.decorations, presentation));
            self.invalidate_line_geometry_cache();
        }
        self.prune_invalid_folded_sections();
        if self.collapsed_front_matter_range().is_some() {
            self.invalidate_line_display_info_for_line(0);
            self.front_matter_group_geometry_dirty = true;
        }
        let finalize_started = Instant::now();
        let generated_preview_is_affected =
            generated_preview_edit_range.as_ref().is_none_or(|range| {
                generated_preview_content_in_range(&self.decorations, range.clone())
            });
        if !self.generated_preview_keys.is_empty()
            && (generated_preview_was_affected || generated_preview_is_affected)
        {
            self.refresh_generated_block_previews();
        }
        self.sync_table_boundary_caret_after_reparse();
        self.retain_valid_active_code_block_display_overrides();
        self.layout_dirty = true;
        self.invalidate_info_panel_cache();
        if let Some(bench) = self.large_document_frame_bench.as_mut() {
            bench
                .reparse_prepare_times
                .push(decorations_started.duration_since(reparse_started));
            bench
                .reparse_decorations_times
                .push(outline_started.duration_since(decorations_started));
            bench
                .reparse_outline_times
                .push(line_display_started.duration_since(outline_started));
            bench
                .reparse_line_display_times
                .push(finalize_started.duration_since(line_display_started));
            bench
                .reparse_finalize_times
                .push(finalize_started.elapsed());
        }
    }

    fn shift_active_code_block_display_overrides(&mut self, transfer: &PendingLineDisplayTransfer) {
        let Some(tab_id) = self.active_tab_id.clone() else {
            return;
        };
        let Some(overrides) = self.code_block_display_overrides.get_mut(&tab_id) else {
            return;
        };
        let mut shifted = HashMap::with_capacity(overrides.len());
        for (line, state) in std::mem::take(overrides) {
            let line = shift_line_after_transfer(
                line,
                transfer.start_line,
                transfer.old_end_line_exclusive,
                transfer.new_end_line_exclusive,
            );
            shifted.insert(line, state);
        }
        *overrides = shifted;
    }

    fn retain_valid_active_code_block_display_overrides(&mut self) {
        let Some(tab_id) = self.active_tab_id.clone() else {
            return;
        };
        let source = self.source_syntax_context.borrow();
        let decorations = source
            .markdown_decorations
            .as_deref()
            .unwrap_or(&self.decorations);
        let is_code = |line: usize| {
            matches!(
                decorations
                    .get(line)
                    .map(|decoration| &decoration.block_type),
                Some(BlockType::CodeBlock | BlockType::CodeBlockFence)
            )
        };
        let table_source_start = self
            .table_source
            .as_ref()
            .map(|source| source.start_line(&self.buffer));
        if let Some(overrides) = self.code_block_display_overrides.get_mut(&tab_id) {
            overrides.retain(|line, _| {
                Some(*line) == table_source_start
                    || (is_code(*line) && (*line == 0 || !is_code(*line - 1)))
            });
        }
    }

    pub(crate) fn code_block_display_override(
        &self,
        start_line: usize,
    ) -> CodeBlockDisplayOverride {
        self.active_tab_id
            .as_ref()
            .and_then(|tab_id| self.code_block_display_overrides.get(tab_id))
            .and_then(|overrides| overrides.get(&start_line))
            .copied()
            .unwrap_or_default()
    }

    pub(crate) fn non_markdown_horizontal_scroll_state(&self) -> EditorHorizontalScrollState {
        self.active_tab_id
            .as_ref()
            .and_then(|tab_id| self.non_markdown_horizontal_scroll_states.get(tab_id))
            .copied()
            .unwrap_or_default()
    }

    pub(crate) fn horizontal_scroll_offset_for_line(&self, line: usize) -> f32 {
        if self.editor_uses_horizontal_text_scroll() {
            return self.non_markdown_horizontal_scroll_state().offset;
        }
        self.code_block_group_start(line)
            .map(|start_line| {
                self.code_block_display_override(start_line)
                    .horizontal_offset
            })
            .unwrap_or(0.0)
    }

    pub(crate) fn apply_non_markdown_horizontal_extent(&mut self, max_offset: f32) -> bool {
        let Some(tab_id) = self.active_tab_id.clone() else {
            return false;
        };
        let state = self
            .non_markdown_horizontal_scroll_states
            .entry(tab_id)
            .or_default();
        let max_offset = state.max_offset.max(max_offset.max(0.0));
        let offset = state.offset.clamp(0.0, max_offset);
        let changed =
            (state.max_offset - max_offset).abs() > 0.5 || (state.offset - offset).abs() > 0.5;
        state.max_offset = max_offset;
        state.offset = offset;
        changed
    }

    pub(crate) fn code_block_group_start(&self, line: usize) -> Option<usize> {
        let is_code = |line: usize| {
            matches!(
                self.decorations
                    .get(line)
                    .map(|decoration| &decoration.block_type),
                Some(BlockType::CodeBlock | BlockType::CodeBlockFence)
            )
        };
        if !is_code(line) {
            return None;
        }
        let mut start = line;
        while start > 0 && is_code(start - 1) {
            start -= 1;
        }
        Some(start)
    }

    pub(crate) fn code_block_line_numbers_enabled(&self, start_line: usize) -> bool {
        self.code_block_display_override(start_line)
            .line_numbers
            .unwrap_or(true)
    }

    pub(crate) fn code_block_word_wrap_enabled(&self, start_line: usize) -> bool {
        self.code_block_display_override(start_line)
            .word_wrap
            .unwrap_or_else(|| {
                !self
                    .table_source
                    .as_ref()
                    .is_some_and(|source| source.contains_line(&self.buffer, start_line))
            })
    }

    pub(crate) fn apply_code_block_horizontal_extents(
        &mut self,
        extents: &HashMap<usize, f32>,
    ) -> bool {
        let Some(tab_id) = self.active_tab_id.clone() else {
            return false;
        };
        let overrides = self.code_block_display_overrides.entry(tab_id).or_default();
        let mut changed = false;
        for (start_line, max_offset) in extents {
            let state = overrides.entry(*start_line).or_default();
            let max_offset = state.max_horizontal_offset.max(max_offset.max(0.0));
            let horizontal_offset = state.horizontal_offset.clamp(0.0, max_offset);
            changed |= (state.max_horizontal_offset - max_offset).abs() > 0.5
                || (state.horizontal_offset - horizontal_offset).abs() > 0.5;
            state.max_horizontal_offset = max_offset;
            state.horizontal_offset = horizontal_offset;
        }
        changed
    }

    pub(crate) fn scroll_code_block_horizontal(&mut self, start_line: usize, delta: f32) -> bool {
        let current = if start_line == NON_MARKDOWN_HORIZONTAL_SCROLL_TARGET {
            self.non_markdown_horizontal_scroll_state().offset
        } else {
            self.code_block_display_override(start_line)
                .horizontal_offset
        };
        self.set_code_block_horizontal_offset(start_line, current + delta)
    }

    fn set_code_block_horizontal_offset(&mut self, start_line: usize, offset: f32) -> bool {
        let Some(tab_id) = self.active_tab_id.clone() else {
            return false;
        };
        if start_line == NON_MARKDOWN_HORIZONTAL_SCROLL_TARGET {
            let state = self
                .non_markdown_horizontal_scroll_states
                .entry(tab_id)
                .or_default();
            let next = offset.clamp(0.0, state.max_offset);
            if (next - state.offset).abs() <= 0.01 {
                return false;
            }
            state.offset = next;
            return true;
        }
        let state = self
            .code_block_display_overrides
            .entry(tab_id)
            .or_default()
            .entry(start_line)
            .or_default();
        let next = offset.clamp(0.0, state.max_horizontal_offset);
        if (next - state.horizontal_offset).abs() <= 0.01 {
            return false;
        }
        state.horizontal_offset = next;
        true
    }

    pub(crate) fn toggle_code_block_display_action(
        &mut self,
        start_line: usize,
        action: CodeBlockDisplayAction,
        cx: &mut Context<Self>,
    ) {
        let line_numbers = self.code_block_line_numbers_enabled(start_line);
        let word_wrap = self.code_block_word_wrap_enabled(start_line);
        let Some(tab_id) = self.active_tab_id.clone() else {
            return;
        };
        let state = self
            .code_block_display_overrides
            .entry(tab_id)
            .or_default()
            .entry(start_line)
            .or_default();
        match action {
            CodeBlockDisplayAction::LineNumbers => {
                state.line_numbers = Some(!line_numbers);
                state.horizontal_offset = 0.0;
                state.max_horizontal_offset = 0.0;
            }
            CodeBlockDisplayAction::WordWrap => {
                state.word_wrap = Some(!word_wrap);
                state.horizontal_offset = 0.0;
                state.max_horizontal_offset = 0.0;
            }
        }
        self.preserve_scroll_for_fold_change();
        let end_line = self.code_block_group_end(start_line).unwrap_or(start_line);
        let lines = (start_line..=end_line).collect::<Vec<_>>();
        self.invalidate_line_display_info_for_lines(&lines);
        if let Some(tab_id) = self.active_tab_id.as_ref() {
            self.tab_layout_cache.remove(tab_id);
        }
        self.layout_dirty = true;
        self.sync_code_block_horizontal_scrollbar(cx);
        cx.notify();
    }

    fn refresh_generated_block_previews(&mut self) -> bool {
        self.refresh_generated_block_previews_with_mode(false)
    }

    pub(crate) fn rerender_generated_block_previews(&mut self) {
        self.preserve_scroll_for_preview_refresh();
        self.refresh_generated_block_previews_with_mode(true);
    }

    fn preserve_scroll_for_preview_refresh(&mut self) {
        // The pointer, not an offset captured before the new preview sizes,
        // owns the viewport while the scrollbar is being dragged.
        if self.editor_scrollbar_drag.is_some() {
            return;
        }
        // A heading navigation already remeasures its target on each frame.
        // Freezing the current offset here would cancel it when a chart becomes visible.
        if outline::outline_navigation_in_progress(
            self.outline_navigation_epoch,
            self.scroll_anim_epoch,
        ) {
            return;
        }
        if self.document_mode_scroll_anchor_is_current() {
            return;
        }
        self.scroll_anim_epoch = self.scroll_anim_epoch.wrapping_add(1);
        self.pending_click_anchor = None;
        self.pending_scroll_to_cursor = false;
        self.pending_center_cursor_in_view = false;
        self.pending_center_cursor_in_view_immediately = false;
        self.center_cursor_confirm_frames = 0;
        self.pending_preview_reveal = Some(PendingPreviewReveal {
            scroll_offset: self.scroll_offset,
        });
    }

    pub(crate) fn invalidate_generated_block_preview_render_caches(&mut self) {
        self.invalidate_mermaid_preview_jobs();
        for cache_key in self.generated_preview_keys.clone() {
            if let Some((_, image)) = self.generated_preview_overlay_cache.remove(&cache_key) {
                self.retired_images.push(image);
            }
            self.generated_preview_svg_cache.remove(&cache_key);
        }
        for cache in self.tab_generated_preview_cache.values_mut() {
            cache.invalidate_render_resources(&mut self.retired_images);
        }
        let mut pane_generated_keys = Vec::new();
        for pane in &mut self.panes {
            for cache in pane.state.tab_generated_preview_cache.values_mut() {
                cache.invalidate_render_resources(&mut self.retired_images);
            }
            pane_generated_keys.extend(pane.state.generated_preview_keys.iter().cloned());
            pane.state.pending_click_anchor = None;
            pane.state.pending_scroll_to_cursor = false;
            pane.state.pending_center_cursor_in_view = false;
            pane.state.pending_center_cursor_in_view_immediately = false;
            pane.state.center_cursor_confirm_frames = 0;
            pane.state.pending_preview_reveal = Some(PendingPreviewReveal {
                scroll_offset: pane.state.scroll_offset,
            });
        }
        for cache_key in pane_generated_keys {
            if let Some((_, image)) = self.generated_preview_overlay_cache.remove(&cache_key) {
                self.retired_images.push(image);
            }
            self.generated_preview_svg_cache.remove(&cache_key);
        }
    }

    fn other_pane_generated_preview_keys(
        panes: &[Pane],
        focused_pane_id: PaneId,
    ) -> HashSet<String> {
        // The focused slot is always a placeholder. During with_pane, the
        // swapped pane's slot holds the focused pane's live state, not its own.
        panes
            .iter()
            .filter(|pane| pane.id != focused_pane_id)
            .flat_map(|pane| pane.state.generated_preview_keys.iter().cloned())
            .collect()
    }

    pub(crate) fn retire_image_cache_entry(&mut self, cache_key: &str) {
        if let Some(Some(image)) = self.image_cache.remove(cache_key) {
            self.retired_images.push(image);
        }
    }

    fn retire_generated_preview_cache_entry(&mut self, cache_key: &str) {
        self.retire_image_cache_entry(cache_key);
        if let Some((_, image)) = self.generated_preview_overlay_cache.remove(cache_key) {
            self.retired_images.push(image);
        }
    }

    pub(crate) fn release_retired_images(&mut self, cx: &mut Context<Self>) {
        for image in std::mem::take(&mut self.retired_images) {
            cx.drop_image(image, None);
        }
    }

    fn visible_generated_previews_need_rendering(&self) -> bool {
        if self.decorations.is_empty() {
            return false;
        }
        let (visible_start, visible_end) = self.generated_preview_priority_line_range();
        let visible_start = visible_start.min(self.decorations.len().saturating_sub(1));
        let visible_end = visible_end.min(self.decorations.len().saturating_sub(1));
        self.decorations[visible_start..=visible_end]
            .iter()
            .enumerate()
            .any(|(relative_line, decoration)| {
                let block_missing = decoration.block_preview.as_ref().is_some_and(|preview| {
                    (!self.image_cache.contains_key(&preview.cache_key)
                        || !self
                            .generated_preview_svg_cache
                            .contains_key(&preview.cache_key)
                        || self.mermaid_preview_needs_refresh(&preview.cache_key))
                        && !self.mermaid_preview_is_pending(&preview.cache_key)
                });
                let line = visible_start + relative_line;
                let line_content = self.buffer.line_content(line);
                let inline_missing = decoration.inline_math_spans.iter().any(|range| {
                    line_content.get(range.clone()).is_some_and(|source| {
                        let key = helpers::inline_math_cache_key(source);
                        !self.image_cache.contains_key(&key)
                            || !self.generated_preview_svg_cache.contains_key(&key)
                    })
                });
                block_missing || inline_missing
            })
    }

    pub(crate) fn ensure_visible_generated_block_previews(&mut self, cx: &mut Context<Self>) {
        if self.visible_generated_previews_need_rendering() {
            // Scrolling into an uncached preview must not queue a restoration of
            // this frame's offset: a later wheel event may already have moved on.
            // Prepaint compensates any newly measured height above the viewport.
            if self.refresh_generated_block_previews() {
                cx.notify();
            }
        }
        self.start_mermaid_preview_worker(cx);
    }

    /// Debounced live rebuild of the chart/formula being edited in code view: the
    /// in-edit raster is frozen on each keystroke (see the freeze in
    /// `refresh_generated_block_previews_with_mode`); this rebuilds it once
    /// typing settles so the render updates live yet stays steady while typing.
    /// Each call resets the timer.
    pub(crate) fn schedule_generated_preview_rerender(&mut self, cx: &mut Context<Self>) {
        let pane_id = self.current_pane_id();
        self.generated_preview_rerender_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(350))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.with_pane_if_alive(pane_id, |this| {
                    this.generated_preview_rerender_task = None;
                    this.rerender_generated_block_previews();
                    cx.notify();
                });
            });
        }));
    }

    fn refresh_generated_block_previews_with_mode(&mut self, force: bool) -> bool {
        let mut preview_entries = Vec::new();
        let mut inline_math_entries = Vec::new();
        for (line, decoration) in self.decorations.iter().enumerate() {
            for range in &decoration.inline_math_spans {
                if let Some(source) = self.buffer.line_content(line).get(range.clone())
                    && !source.trim().is_empty()
                {
                    inline_math_entries.push((
                        line,
                        helpers::inline_math_cache_key(source),
                        source.to_string(),
                    ));
                }
            }
            if let Some(preview) = decoration.block_preview.as_ref()
                && preview.is_anchor
                && !preview.source_text.is_empty()
            {
                preview_entries.push(preview.clone());
            }
        }
        let next_generated_keys = preview_entries
            .iter()
            .map(|preview| preview.cache_key.clone())
            .chain(inline_math_entries.iter().map(|(_, key, _)| key.clone()))
            .collect::<HashSet<_>>();

        // Freeze the chart/formula currently being edited in code view. Its cache
        // key is content-derived, so each keystroke yields a new key with no
        // cached image and forces an immediate re-raster — which made the render
        // jitter on every keystroke. Carry the previous raster (and its SVG) onto
        // the new key so the rebuild loop below skips it; a debounced rebuild
        // (scheduled from prepaint) refreshes it live once typing settles, and an
        // immediate rebuild runs when the cursor leaves code view.
        if !force
            && let Some(old_key) = self.code_mode_preview_key.clone()
            && let Some(new_key) = self.focused_code_mode_preview_key()
            && old_key != new_key
            && !self.image_cache.contains_key(&new_key)
        {
            let frozen_image = match self.image_cache.get(&old_key) {
                Some(Some(image)) => Some(image.clone()),
                _ => None,
            };
            let frozen_svg = self.generated_preview_svg_cache.get(&old_key).cloned();
            if let (Some(frozen_image), Some(frozen_svg)) = (frozen_image, frozen_svg) {
                self.image_cache.insert(new_key.clone(), Some(frozen_image));
                self.generated_preview_svg_cache.insert(new_key, frozen_svg);
                self.generated_preview_rerender_pending = true;
            }
        }

        let (priority_start, priority_end) = self.generated_preview_priority_line_range();
        preview_entries.sort_by_key(|preview| {
            let in_priority_range = generated_preview_intersects_range(
                preview.start_line,
                preview.end_line,
                priority_start,
                priority_end,
            );
            let cursor_distance = preview.start_line.abs_diff(
                self.cursor_line()
                    .min(self.buffer.line_count().saturating_sub(1)),
            );
            (!in_priority_range, cursor_distance, preview.start_line)
        });

        let mut rendered_count = 0usize;
        for preview in preview_entries {
            if !generated_preview_intersects_range(
                preview.start_line,
                preview.end_line,
                priority_start,
                priority_end,
            ) {
                continue;
            }
            let has_cached_image = self.image_cache.contains_key(&preview.cache_key);
            if !force
                && has_cached_image
                && self
                    .generated_preview_svg_cache
                    .contains_key(&preview.cache_key)
                && !self.mermaid_preview_needs_refresh(&preview.cache_key)
            {
                continue;
            }

            if preview.kind == markdown::BlockPreviewKind::Mermaid {
                if force {
                    self.mark_mermaid_preview_dirty(&preview.cache_key);
                }
                self.queue_mermaid_preview(&preview.cache_key, &preview.source_text);
                continue;
            }

            if rendered_count >= GENERATED_PREVIEW_RENDER_BUDGET {
                continue;
            }

            let svg: Arc<str> = (!force)
                .then(|| {
                    self.generated_preview_svg_cache
                        .get(&preview.cache_key)
                        .cloned()
                })
                .flatten()
                .unwrap_or_else(|| {
                    Arc::from(helpers::build_generated_block_preview_svg(
                        preview.kind,
                        &preview.source_text,
                        &self.theme,
                        helpers::GeneratedPreviewFontFamilies {
                            monospace: self.styles.editor.editor_monospace_font_family,
                            body_cjk: self.styles.editor.editor_body_cjk_font_family,
                        },
                    ))
                });
            // The SVG fully determines the rasterized image. On a forced refresh
            // (theme/font/settings change) only re-rasterize when the SVG actually
            // changed; settings that do not affect previews (line height, letter
            // spacing, UI font) leave it identical, so the cached image is reused
            // instead of rebuilding every chart/formula.
            let svg_unchanged = self
                .generated_preview_svg_cache
                .get(&preview.cache_key)
                .is_some_and(|cached| cached.as_ref() == svg.as_ref());
            if force && has_cached_image && svg_unchanged {
                continue;
            }
            self.generated_preview_svg_cache
                .insert(preview.cache_key.clone(), svg.clone());
            let image = helpers::load_generated_preview_image_from_svg_for_editor(
                svg.as_ref(),
                preview.kind,
            )
            .ok()
            .map(Arc::new);
            if let Some(Some(previous)) = self.image_cache.insert(preview.cache_key.clone(), image)
            {
                self.retired_images.push(previous);
            }
            if let Some((_, previous)) = self
                .generated_preview_overlay_cache
                .remove(&preview.cache_key)
            {
                self.retired_images.push(previous);
            }
            rendered_count += 1;
        }

        inline_math_entries.sort_by_key(|(line, _, _)| line.abs_diff(self.cursor_line()));
        for (line, cache_key, source_text) in inline_math_entries {
            if line < priority_start || line > priority_end {
                continue;
            }
            let has_cached_image = self.image_cache.contains_key(&cache_key);
            if !force
                && has_cached_image
                && self.generated_preview_svg_cache.contains_key(&cache_key)
            {
                continue;
            }
            if rendered_count >= GENERATED_PREVIEW_RENDER_BUDGET {
                break;
            }
            let svg: Arc<str> = (!force)
                .then(|| self.generated_preview_svg_cache.get(&cache_key).cloned())
                .flatten()
                .unwrap_or_else(|| {
                    Arc::from(helpers::build_generated_block_preview_svg(
                        markdown::BlockPreviewKind::Math,
                        &source_text,
                        &self.theme,
                        helpers::GeneratedPreviewFontFamilies {
                            monospace: self.styles.editor.editor_monospace_font_family,
                            body_cjk: self.styles.editor.editor_body_cjk_font_family,
                        },
                    ))
                });
            let svg_unchanged = self
                .generated_preview_svg_cache
                .get(&cache_key)
                .is_some_and(|cached| cached.as_ref() == svg.as_ref());
            if force && has_cached_image && svg_unchanged {
                continue;
            }
            self.generated_preview_svg_cache
                .insert(cache_key.clone(), svg.clone());
            let image = helpers::load_generated_preview_image_from_svg_for_editor(
                svg.as_ref(),
                markdown::BlockPreviewKind::Math,
            )
            .ok()
            .map(Arc::new);
            if let Some(Some(previous)) = self.image_cache.insert(cache_key, image) {
                self.retired_images.push(previous);
            }
            rendered_count += 1;
        }

        // Preserve the zoom/pan of the preview currently being edited in code
        // view across content changes: the cache key is content-derived, so each
        // keystroke produces a new key. Carry the old key's view state onto the
        // new key (before the prune below) so the render keeps the user's zoom
        // and pan instead of snapping back to the default fit on every edit.
        if let Some(old_key) = self.code_mode_preview_key.clone()
            && !next_generated_keys.contains(&old_key)
            && let Some(new_key) = self.focused_code_mode_preview_key()
            && next_generated_keys.contains(&new_key)
        {
            let view = self
                .generated_preview_views
                .get(&old_key)
                .copied()
                .unwrap_or_default();
            self.generated_preview_views.insert(new_key.clone(), view);
            self.code_mode_preview_key = Some(new_key);
        }

        self.prune_generated_preview_caches(next_generated_keys);
        rendered_count > 0
    }

    fn generated_preview_priority_line_range(&self) -> (usize, usize) {
        let line_count = self.buffer.line_count();
        if line_count == 0 {
            return (0, 0);
        }

        if self.pending_preview_reveal.is_some()
            && let (Some(first), Some(last)) = (
                self.visible_line_geometry.first(),
                self.visible_line_geometry.last(),
            )
        {
            return (first.0.min(line_count - 1), last.0.min(line_count - 1));
        }

        let viewport_start = self
            .line_at_y((self.scroll_offset - self.padding_top()).max(0.0))
            .min(line_count.saturating_sub(1));
        let viewport_end = self
            .line_at_y(self.scroll_offset + self.editor_visible_height() + self.padding_bottom())
            .min(line_count.saturating_sub(1));
        (viewport_start, viewport_end)
    }

    fn prune_generated_preview_caches(&mut self, next_generated_keys: HashSet<String>) {
        let shared_keys =
            Self::other_pane_generated_preview_keys(&self.panes, self.focused_pane_id);
        let previous_generated_keys =
            std::mem::replace(&mut self.generated_preview_keys, next_generated_keys);
        for stale_key in previous_generated_keys {
            if self.generated_preview_keys.contains(&stale_key) || shared_keys.contains(&stale_key)
            {
                continue;
            }
            self.retire_generated_preview_cache_entry(&stale_key);
            self.generated_preview_svg_cache.remove(&stale_key);
        }
        self.generated_preview_views.retain(|cache_key, _| {
            self.generated_preview_keys.contains(cache_key) || shared_keys.contains(cache_key)
        });
        self.trim_generated_preview_render_caches();
    }

    fn generated_preview_raster_cache_bytes(&self, cache_key: &str) -> usize {
        fn decoded_bytes(image: &RenderImage) -> usize {
            let size = image.size(0);
            let width = i32::from(size.width).max(0) as usize;
            let height = i32::from(size.height).max(0) as usize;
            width * height * 4
        }

        let mut bytes = 0;
        if let Some(Some(image)) = self.image_cache.get(cache_key) {
            bytes += decoded_bytes(image);
        }
        if let Some((_, image)) = self.generated_preview_overlay_cache.get(cache_key) {
            bytes += decoded_bytes(image);
        }
        bytes
    }

    fn trim_generated_preview_render_caches(&mut self) {
        let shared_keys =
            Self::other_pane_generated_preview_keys(&self.panes, self.focused_pane_id);
        let raster_entry_count = self
            .generated_preview_keys
            .iter()
            .filter(|cache_key| {
                self.image_cache.contains_key(*cache_key)
                    || self
                        .generated_preview_overlay_cache
                        .contains_key(*cache_key)
                    || self.generated_preview_views.contains_key(*cache_key)
            })
            .count();
        let total_raster_bytes = self
            .generated_preview_keys
            .iter()
            .map(|cache_key| self.generated_preview_raster_cache_bytes(cache_key))
            .sum::<usize>();

        let (priority_start, priority_end) = self.generated_preview_priority_line_range();
        let cursor_line = self
            .cursor_line()
            .min(self.buffer.line_count().saturating_sub(1));
        let mut ranked_keys = self
            .decorations
            .iter()
            .filter_map(|decoration| decoration.block_preview.as_ref())
            .filter(|preview| preview.is_anchor)
            .filter(|preview| {
                self.image_cache.contains_key(&preview.cache_key)
                    || self
                        .generated_preview_svg_cache
                        .contains_key(&preview.cache_key)
                    || self
                        .generated_preview_overlay_cache
                        .contains_key(&preview.cache_key)
                    || self
                        .generated_preview_views
                        .contains_key(&preview.cache_key)
            })
            .map(|preview| {
                let in_priority_range =
                    preview.start_line <= priority_end && preview.end_line >= priority_start;
                let cursor_distance = preview.start_line.abs_diff(cursor_line);
                (
                    !in_priority_range,
                    cursor_distance,
                    preview.cache_key.clone(),
                )
            })
            .collect::<Vec<_>>();

        for (line, decoration) in self.decorations.iter().enumerate() {
            for range in &decoration.inline_math_spans {
                let Some(source) = self.buffer.line_content(line).get(range.clone()) else {
                    continue;
                };
                let cache_key = helpers::inline_math_cache_key(source);
                if self.image_cache.contains_key(&cache_key)
                    || self.generated_preview_svg_cache.contains_key(&cache_key)
                {
                    ranked_keys.push((
                        !(line >= priority_start && line <= priority_end),
                        line.abs_diff(cursor_line),
                        cache_key,
                    ));
                }
            }
        }

        ranked_keys.sort();
        let mut seen_keys = HashSet::new();
        ranked_keys.retain(|(_, _, cache_key)| seen_keys.insert(cache_key.clone()));
        let mut keep_raster_keys = HashSet::new();
        let mut kept_raster_bytes = 0usize;
        for (_, _, cache_key) in ranked_keys
            .iter()
            .filter(|(_, _, cache_key)| {
                self.image_cache.contains_key(cache_key)
                    || self.generated_preview_overlay_cache.contains_key(cache_key)
                    || self.generated_preview_views.contains_key(cache_key)
            })
            .take(GENERATED_PREVIEW_CACHE_RETAIN)
        {
            let bytes = self.generated_preview_raster_cache_bytes(cache_key);
            // Keep the closest preview even when it alone exceeds the budget,
            // otherwise the one on screen would be dropped every frame.
            if !keep_raster_keys.is_empty()
                && kept_raster_bytes + bytes > GENERATED_PREVIEW_CACHE_BYTE_BUDGET
            {
                break;
            }
            kept_raster_bytes += bytes;
            keep_raster_keys.insert(cache_key.clone());
        }
        if let Some(cache_key) = self.code_mode_preview_key.as_ref() {
            keep_raster_keys.insert(cache_key.clone());
        }
        if let Some(overlay) = self.preview_overlay.as_ref() {
            keep_raster_keys.insert(overlay.cache_key.clone());
        }

        if raster_entry_count > GENERATED_PREVIEW_CACHE_RETAIN
            || total_raster_bytes > GENERATED_PREVIEW_CACHE_BYTE_BUDGET
        {
            let stale_keys = self
                .generated_preview_keys
                .iter()
                .filter(|cache_key| {
                    !keep_raster_keys.contains(*cache_key) && !shared_keys.contains(*cache_key)
                })
                .cloned()
                .collect::<Vec<_>>();
            for cache_key in stale_keys {
                self.retire_generated_preview_cache_entry(&cache_key);
            }
        }

        let svg_entry_count = self
            .generated_preview_svg_cache
            .keys()
            .filter(|cache_key| self.generated_preview_keys.contains(*cache_key))
            .count();
        let total_svg_bytes = self
            .generated_preview_svg_cache
            .iter()
            .filter(|(cache_key, _)| self.generated_preview_keys.contains(*cache_key))
            .map(|(_, svg)| svg.len())
            .sum::<usize>();
        if svg_entry_count <= GENERATED_PREVIEW_SVG_CACHE_RETAIN
            && total_svg_bytes <= GENERATED_PREVIEW_SVG_CACHE_BYTE_BUDGET
        {
            return;
        }

        let mut keep_svg_keys = HashSet::new();
        let mut kept_svg_bytes = 0usize;
        for (_, _, cache_key) in ranked_keys
            .into_iter()
            .take(GENERATED_PREVIEW_SVG_CACHE_RETAIN)
        {
            let bytes = self
                .generated_preview_svg_cache
                .get(&cache_key)
                .map_or(0, |svg| svg.len());
            if bytes == 0 {
                continue;
            }
            if !keep_svg_keys.is_empty()
                && kept_svg_bytes + bytes > GENERATED_PREVIEW_SVG_CACHE_BYTE_BUDGET
            {
                break;
            }
            kept_svg_bytes += bytes;
            keep_svg_keys.insert(cache_key);
        }
        self.generated_preview_svg_cache.retain(|cache_key, _| {
            !self.generated_preview_keys.contains(cache_key)
                || shared_keys.contains(cache_key)
                || keep_svg_keys.contains(cache_key)
        });
    }

    pub(crate) fn active_file_kind(&self) -> Option<&FileKind> {
        self.active_file_kind_cache.as_ref()
    }

    pub(crate) fn active_tab_supports_text_buffer(&self) -> bool {
        self.active_file_kind()
            .is_some_and(FileKind::supports_text_buffer)
    }

    pub(crate) fn active_tab_is_non_markdown_text(&self) -> bool {
        self.active_file_kind()
            .is_some_and(|file_kind| file_kind.supports_text_buffer() && !file_kind.is_markdown())
    }

    pub(crate) fn editor_uses_code_gutter(&self) -> bool {
        self.source_mode || self.active_tab_is_non_markdown_text()
    }

    pub(crate) fn editor_uses_horizontal_text_scroll(&self) -> bool {
        self.editor_uses_code_gutter() && !self.editor_wraps_to_available_width()
    }

    pub(crate) fn source_highlight_language(&self) -> Option<&str> {
        match self.active_file_kind() {
            Some(FileKind::Code { language }) => Some(language),
            _ => None,
        }
    }

    /// Buffer ranges of all occurrences of the currently selected text, excluding
    /// the active selection itself. Returns empty for trivial/whitespace/multi-line
    /// selections to avoid visual noise.
    pub(crate) fn selection_match_ranges(&self) -> Vec<std::ops::Range<usize>> {
        let sel = self.cursor.selection_range();
        if sel.start >= sel.end {
            return Vec::new();
        }
        let text = self.buffer.text();
        if sel.end > text.len() {
            return Vec::new();
        }
        let sel = self.buffer.clamp_offset(sel.start)..self.buffer.clamp_offset(sel.end);
        if sel.start >= sel.end {
            return Vec::new();
        }
        let needle = &text[sel.start..sel.end];
        if needle.is_empty()
            || needle.len() > 200
            || needle.contains('\n')
            || needle.trim().is_empty()
        {
            return Vec::new();
        }

        let mut ranges = Vec::new();
        let selections: Vec<_> = self
            .all_cursors_snapshot()
            .iter()
            .map(Cursor::selection_range)
            .collect();
        let mut search_from = 0usize;
        while let Some(rel) = text[search_from..].find(needle) {
            let start = search_from + rel;
            let end = start + needle.len();
            if !selections
                .iter()
                .any(|selection| selection.start < end && start < selection.end)
            {
                ranges.push(start..end);
                if ranges.len() >= 500 {
                    break;
                }
            }
            search_from = end;
            if search_from >= text.len() {
                break;
            }
            while !text.is_char_boundary(search_from) {
                search_from += 1;
            }
        }
        ranges
    }

    fn bracket_matching_enabled_at(&self, offset: usize) -> bool {
        if self.active_tab_is_non_markdown_text() {
            return true;
        }
        if !self.active_tab_is_markdown() {
            return false;
        }
        let (line, _) = self.buffer.offset_to_line_col(offset);
        self.decorations.get(line).is_some_and(|decoration| {
            matches!(
                decoration.block_type,
                crate::markdown::BlockType::CodeBlock | crate::markdown::BlockType::CodeBlockFence
            )
        })
    }

    /// When the cursor sits next to a bracket (and bracket matching is enabled for
    /// the current context), returns the two single-char buffer ranges of the
    /// bracket and its nesting-aware partner.
    pub(crate) fn bracket_match_ranges(&self) -> Vec<std::ops::Range<usize>> {
        if self.cursor.has_selection() {
            return Vec::new();
        }
        let cursor = self.cursor.offset;
        if !self.bracket_matching_enabled_at(cursor) {
            return Vec::new();
        }
        let text = self.buffer.text();
        let bytes = text.as_bytes();
        let is_bracket = |b: u8| matches!(b, b'(' | b')' | b'[' | b']' | b'{' | b'}');

        let bracket_pos = if cursor > 0 && cursor <= bytes.len() && is_bracket(bytes[cursor - 1]) {
            Some(cursor - 1)
        } else if cursor < bytes.len() && is_bracket(bytes[cursor]) {
            Some(cursor)
        } else {
            None
        };
        let Some(pos) = bracket_pos else {
            return Vec::new();
        };
        let Some(partner) = matching_bracket_offset(&text, pos) else {
            return Vec::new();
        };
        vec![pos..pos + 1, partner..partner + 1]
    }

    pub(crate) fn active_tab_supports_text_search(&self) -> bool {
        self.active_file_kind()
            .is_some_and(FileKind::supports_text_search)
    }

    pub(crate) fn active_tab_is_pdf(&self) -> bool {
        matches!(self.active_file_kind(), Some(FileKind::Pdf))
    }

    pub(crate) fn active_tab_supports_persistent_save(&self) -> bool {
        !self.active_tab_is_read_only()
            && self
                .active_file_kind()
                .is_some_and(FileKind::supports_persistent_save)
    }

    pub(crate) fn sync_active_tab_dirty_state(&mut self) {
        let Some(index) = self.active_tab_index() else {
            return;
        };
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        if tab.kind != TabKind::Editor {
            tab.is_dirty = false;
            return;
        }
        if !tab
            .file_kind
            .as_ref()
            .is_some_and(FileKind::supports_text_buffer)
        {
            tab.is_dirty = false;
            return;
        }

        let current_text = self.buffer.text();
        tab.is_dirty = if tab.path.is_none() {
            text_tab_is_dirty(None, current_text)
        } else if let Some(saved) = tab.history.saved_text.as_deref() {
            text_tab_is_dirty(Some(saved), current_text)
        } else if let Some(hash) = tab.recovery.source_content_hash.as_deref() {
            file_ops::content_hash(current_text.as_bytes()) != hash
        } else {
            tab.is_dirty
        };
        self.refresh_line_diff();
    }

    /// Markdown editor identity, including Source (which is never a Code tab).
    pub(crate) fn active_tab_uses_markdown_editor(&self) -> bool {
        self.active_file_kind().is_some_and(FileKind::is_markdown)
    }

    /// Rendered-Markdown input assistance. Keep this distinct from editor
    /// identity so Source cannot trigger rendered-cell operations or list renumbering.
    pub(crate) fn active_tab_is_markdown(&self) -> bool {
        !self.source_mode && self.active_tab_uses_markdown_editor()
    }

    pub(crate) fn active_tab_is_image(&self) -> bool {
        self.active_file_kind().is_some_and(FileKind::is_image)
    }

    pub(crate) fn active_tab_is_binary(&self) -> bool {
        self.active_file_kind().is_some_and(FileKind::is_binary)
    }

    pub(crate) fn active_tab_is_read_only(&self) -> bool {
        self.active_tab_index()
            .is_some_and(|i| self.tabs[i].remote_text_unavailable())
            || editor_is_read_only(self.embedded_read_only, self.reading_mode)
    }

    pub(crate) fn active_tab_can_start_content_edit(&self) -> bool {
        if self
            .active_tab_index()
            .is_some_and(|i| self.tabs[i].remote_text_unavailable())
        {
            return false;
        }
        editor_can_start_content_edit(
            self.embedded_read_only,
            self.active_tab_supports_text_buffer(),
        )
    }

    pub(crate) fn begin_content_edit(&mut self, _cx: &mut Context<Self>) -> bool {
        if self.line_diff_selection.is_some() {
            return false;
        }
        if !self.active_tab_can_start_content_edit() {
            return false;
        }
        self.minimap_state.cancel_drag();
        self.reconcile_folded_cursors();
        self.clip_folded_selections_for_edit();
        self.capture_typing_scroll_guard();
        true
    }

    pub(crate) fn markdown_syntax_expansion_allowed(&self) -> bool {
        !self.source_mode
            && markdown_syntax_expansion_allowed(self.embedded_read_only, self.reading_mode)
    }

    pub(crate) fn active_image_view_state(&self) -> Option<ImageViewState> {
        self.active_tab_index()
            .and_then(|index| self.tabs.get(index))
            .and_then(|tab| {
                tab.file_kind
                    .as_ref()
                    .filter(|kind| kind.is_image())
                    .map(|_| tab.image_view)
            })
    }

    pub(crate) fn active_image_view_state_mut(&mut self) -> Option<&mut ImageViewState> {
        let index = self.active_tab_index()?;
        let tab = self.tabs.get_mut(index)?;
        tab.file_kind.as_ref().filter(|kind| kind.is_image())?;
        Some(&mut tab.image_view)
    }

    pub(crate) fn reset_active_image_view(&mut self) {
        if let Some(image_view) = self.active_image_view_state_mut() {
            *image_view = ImageViewState::default();
        }
    }

    pub(crate) fn zoom_active_image_view(&mut self, factor: f32, anchor: Option<Point<Pixels>>) {
        let viewport_width = self.last_viewport_width.max(1.0);
        let viewport_height = self.last_viewport_height.max(1.0);
        let origin = self.content_origin;
        if let Some(image_view) = self.active_image_view_state_mut() {
            let old_zoom = image_view.zoom_factor;
            let new_zoom = (old_zoom * factor).clamp(0.2, 8.0);
            if let Some(anchor) = anchor
                && old_zoom > 0.0
            {
                let ratio = new_zoom / old_zoom;
                let center_x = f32::from(origin.x) + viewport_width * 0.5;
                let center_y = f32::from(origin.y) + viewport_height * 0.5;
                let rel_x = f32::from(anchor.x) - center_x;
                let rel_y = f32::from(anchor.y) - center_y;
                image_view.pan_x = rel_x - (rel_x - image_view.pan_x) * ratio;
                image_view.pan_y = rel_y - (rel_y - image_view.pan_y) * ratio;
            }
            image_view.zoom_factor = new_zoom;
        }
        self.clamp_active_image_view();
    }

    pub(crate) fn clamp_active_image_view(&mut self) {
        let image_size = self.active_image_dimensions();
        let viewport_width = self.last_viewport_width.max(1.0);
        let viewport_height = self.last_viewport_height.max(1.0);
        if let Some(image_view) = self.active_image_view_state_mut() {
            image_view.zoom_factor = image_view.zoom_factor.clamp(0.2, 8.0);
            if let Some((image_width, image_height)) = image_size {
                let fit_scale = viewport_width / image_width;
                let display_width = image_width * fit_scale * image_view.zoom_factor;
                let display_height = image_height * fit_scale * image_view.zoom_factor;
                image_view.pan_x =
                    preview_overlay::clamp_pan(image_view.pan_x, display_width, viewport_width);
                image_view.pan_y =
                    preview_overlay::clamp_pan(image_view.pan_y, display_height, viewport_height);
            } else {
                image_view.pan_x = 0.0;
                image_view.pan_y = 0.0;
            }
        }
    }

    pub(crate) fn preview_overlay_state(&self) -> Option<&PreviewOverlayState> {
        self.preview_overlay.as_ref()
    }

    pub(crate) fn preview_overlay_state_mut(&mut self) -> Option<&mut PreviewOverlayState> {
        self.preview_overlay.as_mut()
    }

    pub(crate) fn close_preview_overlay(&mut self) {
        self.preview_overlay = None;
        self.preview_overlay_press = None;
        self.preview_overlay_bounds = None;
        self.preview_overlay_image_bounds = None;
        self.preview_overlay_action_areas.clear();
        self.hovering_preview_overlay_action = None;
        self.image_drag_state = None;
    }

    pub(crate) fn generated_preview_view(&self, cache_key: &str) -> ImageViewState {
        self.generated_preview_views
            .get(cache_key)
            .copied()
            .unwrap_or_default()
    }

    pub(crate) fn generated_preview_view_mut(&mut self, cache_key: &str) -> &mut ImageViewState {
        self.generated_preview_views
            .entry(cache_key.to_string())
            .or_default()
    }

    pub(crate) fn reset_generated_preview_view(&mut self, cache_key: &str) {
        self.generated_preview_views
            .insert(cache_key.to_string(), ImageViewState::default());
    }

    /// The cache key of the preview whose source currently contains the cursor
    /// (i.e. the one shown in code/edit mode), or None when the cursor is not
    /// editing any preview.
    pub(crate) fn focused_code_mode_preview_key(&self) -> Option<String> {
        if let Some(range) = self.current_reveal_source_range() {
            let first = self.buffer.offset_to_line_col(range.start).0;
            let last = self.buffer.offset_to_line_col(range.end - 1).0;
            if let Some(preview) = self.decorations.get(first..=last).and_then(|decorations| {
                decorations
                    .iter()
                    .filter_map(|d| d.block_preview.as_ref())
                    .find(|preview| {
                        range.start < preview.source_range.end
                            && preview.source_range.start < range.end
                    })
            }) {
                return Some(preview.cache_key.clone());
            }
        }
        if !self.markdown_syntax_expansion_allowed() {
            return None;
        }
        let cursor_line = self.buffer.offset_to_line_col(self.cursor.offset).0;
        let preview = self.decorations.get(cursor_line)?.block_preview.as_ref()?;
        if (preview.start_line..=preview.end_line).contains(&cursor_line)
            && preview.source_range.start <= self.cursor.offset
            && self.cursor.offset <= preview.source_range.end
        {
            Some(preview.cache_key.clone())
        } else {
            None
        }
    }

    pub(crate) fn zoom_generated_preview_view(&mut self, cache_key: &str, factor: f32) {
        let view = self.generated_preview_view_mut(cache_key);
        view.zoom_factor = (view.zoom_factor * factor).clamp(0.25, 6.0);
        view.pan_x = view.pan_x.clamp(-5000.0, 5000.0);
        view.pan_y = view.pan_y.clamp(-5000.0, 5000.0);
    }

    pub(crate) fn sync_generated_preview_action_opacity(&mut self, cx: &mut Context<Self>) {
        let visible_line = self
            .hovering_generated_preview_action
            .map(|(line, _)| line)
            .or(self.hovering_generated_preview_line)
            .or(self.hovering_code_block_start);
        if visible_line.is_some() {
            self.generated_preview_actions_visible_line = visible_line;
        }
        let target = if visible_line.is_some() { 1.0 } else { 0.0 };
        if !self.animations_enabled() {
            if self.generated_preview_actions_opacity != target {
                cx.notify();
            }
            self.generated_preview_actions_opacity_epoch =
                self.generated_preview_actions_opacity_epoch.wrapping_add(1);
            self.generated_preview_actions_opacity_task = None;
            self.generated_preview_actions_opacity = target;
            self.generated_preview_actions_opacity_target = target;
            self.generated_preview_actions_visible_line = visible_line;
            return;
        }
        if (self.generated_preview_actions_opacity_target - target).abs() <= 0.001 {
            return;
        }

        self.generated_preview_actions_opacity_target = target;
        self.generated_preview_actions_opacity_epoch += 1;
        let epoch = self.generated_preview_actions_opacity_epoch;
        let pane_id = self.current_pane_id();
        self.generated_preview_actions_opacity_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let done = this
                    .update(cx, |this, cx| {
                        this.with_pane_if_alive(pane_id, |this| {
                            if this.generated_preview_actions_opacity_epoch != epoch {
                                return true;
                            }
                            let diff = this.generated_preview_actions_opacity_target
                                - this.generated_preview_actions_opacity;
                            if diff.abs() <= 0.01 {
                                this.generated_preview_actions_opacity =
                                    this.generated_preview_actions_opacity_target;
                                if this.generated_preview_actions_opacity <= 0.01 {
                                    this.generated_preview_actions_visible_line = None;
                                }
                                this.generated_preview_actions_opacity_task = None;
                                cx.notify();
                                return true;
                            }
                            this.generated_preview_actions_opacity += diff * 0.22;
                            cx.notify();
                            false
                        })
                        .unwrap_or(true)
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

    pub(crate) fn reset_preview_overlay_view(&mut self) {
        if let Some(overlay) = self.preview_overlay_state_mut() {
            overlay.view = ImageViewState::default();
        }
    }

    pub(crate) fn zoom_preview_overlay_view(&mut self, factor: f32) {
        self.zoom_preview_overlay_view_at(factor, None);
    }

    pub(crate) fn zoom_preview_overlay_view_at(
        &mut self,
        factor: f32,
        anchor: Option<Point<Pixels>>,
    ) {
        let bounds = self.preview_overlay_bounds;
        if let Some(overlay) = self.preview_overlay_state_mut() {
            let old_zoom = overlay.view.zoom_factor;
            let new_zoom = (old_zoom * factor).clamp(0.25, 6.0);
            if let (Some(anchor), Some(bounds)) = (anchor, bounds)
                && old_zoom > 0.0
            {
                let ratio = new_zoom / old_zoom;
                let center_x = f32::from(bounds.left()) + f32::from(bounds.size.width) * 0.5;
                let center_y = f32::from(bounds.top()) + f32::from(bounds.size.height) * 0.5;
                let rel_x = f32::from(anchor.x) - center_x;
                let rel_y = f32::from(anchor.y) - center_y;
                overlay.view.pan_x = rel_x - (rel_x - overlay.view.pan_x) * ratio;
                overlay.view.pan_y = rel_y - (rel_y - overlay.view.pan_y) * ratio;
            }
            overlay.view.zoom_factor = new_zoom;
        }
        self.clamp_preview_overlay_view();
    }

    pub(crate) fn preview_overlay_dimensions(&self) -> Option<(f32, f32)> {
        let overlay = self.preview_overlay.as_ref()?;
        let image = self.image_cache.get(&overlay.cache_key)?.as_ref()?;
        let size = image.size(0);
        Some((size.width.0 as f32, size.height.0 as f32))
    }

    pub(crate) fn clamp_preview_overlay_view(&mut self) {
        let Some(bounds) = self.preview_overlay_bounds else {
            return;
        };
        let Some((image_width, image_height)) = self.preview_overlay_dimensions() else {
            return;
        };
        let Some(overlay) = self.preview_overlay.as_mut() else {
            return;
        };

        let view = &mut overlay.view;
        view.zoom_factor = view.zoom_factor.clamp(0.1, 6.0);

        let viewport_width = f32::from(bounds.size.width).max(1.0);
        let viewport_height = f32::from(bounds.size.height).max(1.0);
        let preview_kind = overlay
            .line_idx
            .and_then(|line_idx| self.decorations.get(line_idx))
            .and_then(|decoration| decoration.block_preview.as_ref())
            .map(|preview| preview.kind);
        let (intrinsic_width, intrinsic_height) = if let Some(preview_kind) = preview_kind {
            helpers::intrinsic_generated_preview_size_for_kind(
                image_width,
                image_height,
                preview_kind,
            )
        } else {
            (image_width, image_height)
        };
        let is_chart = matches!(preview_kind, Some(markdown::BlockPreviewKind::Mermaid));
        let chrome = crate::ui::self_drawn::ImagePreviewChrome::new(&self.styles.self_drawn);
        let fit_scale = chrome.fit_scale(
            intrinsic_width,
            intrinsic_height,
            viewport_width,
            viewport_height,
            is_chart,
        );
        let display_width = intrinsic_width * fit_scale * view.zoom_factor;
        let display_height = intrinsic_height * fit_scale * view.zoom_factor;
        let (pan_width, pan_height) = if is_chart {
            chrome.inner_size(viewport_width, viewport_height)
        } else {
            (viewport_width, viewport_height)
        };
        view.pan_x = preview_overlay::clamp_pan(view.pan_x, display_width, pan_width);
        view.pan_y = preview_overlay::clamp_pan(view.pan_y, display_height, pan_height);
    }

    pub(crate) fn active_image_dimensions(&self) -> Option<(f32, f32)> {
        let tab = self
            .active_tab_index()
            .and_then(|index| self.tabs.get(index))?;
        let path = tab.path.as_ref()?;
        let key = path.to_string_lossy();
        let image = self.image_cache.get(key.as_ref())?.as_ref()?;
        let size = image.size(0);
        Some((size.width.0 as f32, size.height.0 as f32))
    }

    pub(crate) fn cursor_line(&self) -> usize {
        self.buffer.offset_to_line_col(self.cursor.offset).0
    }

    /// Compute the byte column where content starts on a line (after block prefix).
    /// Returns 0 if the line has no block prefix.
    pub(crate) fn line_content_start_col(&self, line: usize) -> usize {
        let block_type = self.decorations.get(line).map(|d| &d.block_type);
        let content = self.buffer.line_content(line);
        let leading_ws = content.len() - content.trim_start_matches([' ', '\t']).len();
        let trimmed = &content[leading_ws..];
        let prefix_len = match block_type {
            Some(BlockType::OrderedList) => markdown::ordered_list_prefix_len(trimmed),
            Some(BlockType::UnorderedList) => {
                if trimmed.starts_with("- ")
                    || trimmed.starts_with("* ")
                    || trimmed.starts_with("+ ")
                {
                    2
                } else {
                    0
                }
            }
            Some(BlockType::TaskList(_)) => task_prefix_len(trimmed),
            Some(BlockType::Blockquote) => {
                if trimmed.starts_with("> ") {
                    2
                } else if trimmed.starts_with(">") {
                    1
                } else {
                    0
                }
            }
            Some(BlockType::Heading(n)) => (*n as usize) + 1, // "# " = level + space
            _ => 0,
        };
        if prefix_len > 0 {
            leading_ws + prefix_len
        } else {
            0
        }
    }

    /// After vertical cursor movement, if cursor lands within the block prefix
    /// of the destination line, snap it to the content start.
    pub(crate) fn snap_cursor_to_content(&mut self) {
        if self.source_mode || self.active_tab_is_non_markdown_text() {
            return;
        }
        let line = self.cursor_line();
        let line_start = self.buffer.line_start(line);
        let previous_offset = self.cursor.offset;
        let cursor_col = self.cursor.offset - line_start;
        if let Some(col) = self.table_cell_col_for_line_col(line, cursor_col) {
            if col != cursor_col {
                self.cursor.move_to(line_start + col, &self.buffer);
                self.clear_wrap_boundary_affinity();
            }
            return;
        }
        let content_start = self.line_content_start_col(line);
        if content_start > 0 && cursor_col < content_start {
            self.cursor
                .move_to(line_start + content_start, &self.buffer);
            if self.cursor.offset != previous_offset {
                self.clear_wrap_boundary_affinity();
            }
        }
    }

    /// Skip unpainted Markdown table separators, but retain front-matter
    /// delimiter rows so keyboard focus can reveal their transparent source.
    pub(crate) fn skip_table_separator_line(&mut self, downward: bool) {
        if let Some(offset) = table_separator_skip_offset(
            &self.buffer,
            &self.decorations,
            self.cursor.offset,
            downward,
        ) {
            self.cursor.move_to(offset, &self.buffer);
            self.snap_cursor_to_content();
        }
    }

    /// Table rows only paint a caret inside a cell's own range; a column that
    /// falls on a `|` (or the separator row) would leave the caret invisible.
    /// Returns the nearest column inside a cell, or `None` for non-table lines.
    fn table_cell_col_for_line_col(&self, line: usize, col: usize) -> Option<usize> {
        let table_info = self.decorations.get(line)?.table_info.as_ref()?;
        if table_info.is_separator || table_info.cell_ranges.is_empty() {
            return None;
        }
        let ranges = input_table::rendered_cell_ranges(table_info, self.buffer.line_content(line));
        if ranges
            .iter()
            .any(|range| (range.start..=range.end).contains(&col))
        {
            return Some(col);
        }
        ranges
            .iter()
            .map(|range| {
                let clamped = col.clamp(range.start, range.end);
                (clamped.abs_diff(col), clamped)
            })
            .min_by_key(|(distance, _)| *distance)
            .map(|(_, clamped)| clamped)
    }

    pub(crate) fn has_extra_cursors(&self) -> bool {
        !self.extra_cursors.is_empty()
    }

    pub(crate) fn marked_ranges(&self) -> impl Iterator<Item = &Range<usize>> {
        self.marked_range
            .iter()
            .chain(self.extra_marked_ranges.iter())
    }

    pub(crate) fn clear_marked_ranges(&mut self) {
        self.marked_range = None;
        self.extra_marked_ranges.clear();
        self.sync_front_matter_group_focus();
    }

    pub(crate) fn clear_vertical_move_goal_x(&mut self) {
        self.vertical_move_goal_x = None;
        self.last_scroll_cursor_visual_x = None;
    }

    pub(crate) fn set_wrap_boundary_affinity(
        &mut self,
        offset: usize,
        kind: WrapBoundaryAffinityKind,
    ) {
        self.wrap_boundary_affinity = Some(WrapBoundaryAffinity { offset, kind });
    }

    pub(crate) fn clear_wrap_boundary_affinity(&mut self) {
        self.wrap_boundary_affinity = None;
    }

    pub(crate) fn reset_cursor_visual_targeting(&mut self) {
        self.clear_occurrence_reveal();
        self.clear_vertical_move_goal_x();
        self.clear_wrap_boundary_affinity();
    }

    pub(crate) fn clear_extra_cursors(&mut self) {
        self.clear_occurrence_reveal();
        self.extra_cursors.clear();
        self.extra_marked_ranges.clear();
    }

    fn collect_multi_cursor_targets_desc(&self) -> Vec<(usize, usize, bool)> {
        source_input::normalize_targets(self.cursor_states_with_primary_flag(), &self.buffer)
            .into_iter()
            .rev()
            .map(|(cursor, primary)| (cursor.offset, cursor.anchor, primary))
            .collect()
    }

    fn apply_multi_cursor_resolved_edits(
        &mut self,
        edits: Vec<MultiCursorResolvedEdit>,
    ) -> Vec<(usize, bool)> {
        let (cursor_positions, ordered_list_updates) = finalize_multi_cursor_edits(edits);

        self.extra_cursors.clear();
        for (pos, is_primary) in cursor_positions {
            let clamped = pos.min(self.buffer.len());
            if is_primary {
                self.cursor.offset = clamped;
                self.cursor.anchor = clamped;
            } else {
                self.extra_cursors.push(Cursor {
                    offset: clamped,
                    anchor: clamped,
                });
            }
        }

        if !self.extra_cursors.is_empty() {
            self.dedup_cursors();
        }

        ordered_list_updates
    }

    /// Collect all cursor offsets+anchors sorted by offset (ascending).
    pub(crate) fn all_cursor_ranges(&self) -> Vec<(usize, usize)> {
        let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(1 + self.extra_cursors.len());
        ranges.push((self.cursor.offset, self.cursor.anchor));
        for c in &self.extra_cursors {
            ranges.push((c.offset, c.anchor));
        }
        ranges.sort_by_key(|&(offset, _)| offset);
        ranges
    }

    pub(crate) fn all_cursors_snapshot(&self) -> Vec<Cursor> {
        let mut cursors = Vec::with_capacity(1 + self.extra_cursors.len());
        cursors.push(self.cursor);
        cursors.extend(self.extra_cursors.iter().copied());
        cursors
    }

    /// Add a new cursor at the given offset, deduplicating if one already exists there.
    /// The new cursor becomes the primary (for IME positioning); the old primary
    /// is moved to extra_cursors.
    pub(crate) fn add_cursor_at(&mut self, offset: usize, anchor: usize) {
        let offset = offset.min(self.buffer.len());
        let anchor = anchor.min(self.buffer.len());
        // Check no existing cursor is at this exact location
        if self.cursor.offset == offset && self.cursor.anchor == anchor {
            return;
        }
        for c in &self.extra_cursors {
            if c.offset == offset && c.anchor == anchor {
                return;
            }
        }
        // Move current primary to extra, make new one primary
        let old_primary = Cursor {
            offset: self.cursor.offset,
            anchor: self.cursor.anchor,
        };
        self.extra_cursors.push(old_primary);
        self.cursor.offset = offset;
        self.cursor.anchor = anchor;
    }

    /// Apply a text insertion across all cursors. Cursors are processed from end
    /// to start so that earlier offsets remain valid.
    pub(crate) fn multi_cursor_insert(&mut self, text: &str) {
        if text.contains('\n') {
            self.skip_folded_anchor_for_line_break();
        }
        if self.source_mode {
            self.apply_source_literal_insert(text);
            return;
        }
        if self.extra_cursors.is_empty() {
            let range = self.cursor.selection_range();
            let text = self.table_cell_input_text(&range, text);
            if self.pending_line_display_transfer.is_none() {
                self.queue_non_markdown_line_display_transfer(&range, &text);
            }
            self.cursor.insert(&mut self.buffer, &text);
            return;
        }
        let all = self.collect_multi_cursor_targets_desc();

        let replacements: Vec<_> = all
            .iter()
            .map(|(offset, anchor, _)| {
                self.table_cell_input_text(&((*offset).min(*anchor)..(*offset).max(*anchor)), text)
            })
            .collect();
        let folded_anchors = self.snapshot_folded_anchor_offsets();
        let mut edits = Vec::with_capacity(all.len());
        let mut fold_edits = Vec::with_capacity(all.len());

        for ((offset, anchor, is_primary), text) in all.iter().zip(&replacements) {
            let range_start = (*offset).min(*anchor);
            let range_end = (*offset).max(*anchor);
            let text_len = text.len();
            fold_edits.push((range_start..range_end, text_len));
            self.buffer.replace(range_start..range_end, text);
            edits.push(MultiCursorResolvedEdit {
                start: range_start,
                cursor_after: range_start + text_len,
                delta: text_len as isize - (range_end - range_start) as isize,
                is_primary: *is_primary,
                ordered_list_update: None,
            });
        }

        self.remap_folded_anchor_offsets(folded_anchors, &fold_edits);
        self.apply_multi_cursor_resolved_edits(edits);
    }

    /// Apply backspace across all cursors.
    pub(crate) fn multi_cursor_backspace(&mut self) {
        self.apply_semantic_delete(table_cell_list_edit::DeleteAction::Backward);
    }

    /// Apply delete (forward) across all cursors.
    pub(crate) fn multi_cursor_delete(&mut self) {
        self.apply_semantic_delete(table_cell_list_edit::DeleteAction::Forward);
    }

    /// Move all cursors left.
    pub(crate) fn multi_cursor_move_left(&mut self) {
        let previous = self.all_cursors_snapshot();
        self.cursor.move_left(&self.buffer);
        for c in &mut self.extra_cursors {
            c.move_left(&self.buffer);
        }
        self.skip_folded_caret_navigation(&previous);
        self.dedup_cursors();
    }

    /// Move all cursors right.
    pub(crate) fn multi_cursor_move_right(&mut self) {
        let previous = self.all_cursors_snapshot();
        self.cursor.move_right(&self.buffer);
        for c in &mut self.extra_cursors {
            c.move_right(&self.buffer);
        }
        self.skip_folded_caret_navigation(&previous);
        self.dedup_cursors();
    }

    /// Move all cursors up.
    pub(crate) fn multi_cursor_move_up(&mut self) {
        let previous = self.all_cursors_snapshot();
        self.cursor.move_up(&self.buffer);
        for c in &mut self.extra_cursors {
            c.move_up(&self.buffer);
        }
        self.skip_folded_caret_navigation(&previous);
        self.dedup_cursors();
    }

    /// Move all cursors down.
    pub(crate) fn multi_cursor_move_down(&mut self) {
        let previous = self.all_cursors_snapshot();
        self.cursor.move_down(&self.buffer);
        for c in &mut self.extra_cursors {
            c.move_down(&self.buffer);
        }
        self.skip_folded_caret_navigation(&previous);
        self.dedup_cursors();
    }

    /// Select left for all cursors.
    pub(crate) fn multi_cursor_select_left(&mut self) {
        let previous = self.all_cursors_snapshot();
        self.cursor.select_left(&self.buffer);
        for c in &mut self.extra_cursors {
            c.select_left(&self.buffer);
        }
        self.skip_folded_selection_navigation(&previous);
        self.dedup_cursors();
    }

    /// Select right for all cursors.
    pub(crate) fn multi_cursor_select_right(&mut self) {
        let previous = self.all_cursors_snapshot();
        self.cursor.select_right(&self.buffer);
        for c in &mut self.extra_cursors {
            c.select_right(&self.buffer);
        }
        self.skip_folded_selection_navigation(&previous);
        self.dedup_cursors();
    }

    /// Select up for all cursors.
    pub(crate) fn multi_cursor_select_up(&mut self) {
        let previous = self.all_cursors_snapshot();
        self.cursor.select_up(&self.buffer);
        for c in &mut self.extra_cursors {
            c.select_up(&self.buffer);
        }
        self.skip_folded_selection_navigation(&previous);
        self.dedup_cursors();
    }

    /// Select down for all cursors.
    pub(crate) fn multi_cursor_select_down(&mut self) {
        let previous = self.all_cursors_snapshot();
        self.cursor.select_down(&self.buffer);
        for c in &mut self.extra_cursors {
            c.select_down(&self.buffer);
        }
        self.skip_folded_selection_navigation(&previous);
        self.dedup_cursors();
    }

    /// Move all cursors to line start.
    pub(crate) fn multi_cursor_move_to_line_start(&mut self) {
        self.cursor.move_to_line_start(&self.buffer);
        for c in &mut self.extra_cursors {
            c.move_to_line_start(&self.buffer);
        }
        self.dedup_cursors();
    }

    /// Move all cursors to line end.
    pub(crate) fn multi_cursor_move_to_line_end(&mut self) {
        self.cursor.move_to_line_end(&self.buffer);
        for c in &mut self.extra_cursors {
            c.move_to_line_end(&self.buffer);
        }
        self.dedup_cursors();
    }

    pub(crate) fn multi_cursor_move_word_left(&mut self) {
        let previous = self.all_cursors_snapshot();
        self.cursor.move_word_left(&self.buffer);
        for c in &mut self.extra_cursors {
            c.move_word_left(&self.buffer);
        }
        self.skip_folded_caret_navigation(&previous);
        self.dedup_cursors();
    }

    pub(crate) fn multi_cursor_move_word_right(&mut self) {
        let previous = self.all_cursors_snapshot();
        self.cursor.move_word_right(&self.buffer);
        for c in &mut self.extra_cursors {
            c.move_word_right(&self.buffer);
        }
        self.skip_folded_caret_navigation(&previous);
        self.dedup_cursors();
    }

    pub(crate) fn multi_cursor_delete_word_left(&mut self) {
        self.apply_semantic_delete(table_cell_list_edit::DeleteAction::Word { backwards: true });
    }

    pub(crate) fn multi_cursor_delete_word_right(&mut self) {
        self.apply_semantic_delete(table_cell_list_edit::DeleteAction::Word { backwards: false });
    }

    pub(crate) fn multi_cursor_enter(&mut self) {
        let plans = self
            .collect_multi_cursor_targets_desc()
            .into_iter()
            .map(|(offset, anchor, primary)| {
                let cursor = Cursor { offset, anchor };
                let plan = self
                    .table_cell_enter_plan(cursor, false)
                    .unwrap_or_else(|| {
                        let line = self.buffer.offset_to_line_col(offset).0;
                        let kind = self
                            .decorations
                            .get(line)
                            .map(|d| &d.block_type)
                            .unwrap_or(&BlockType::Normal);
                        table_cell_list_edit::enter(
                            self.buffer.text(),
                            self.buffer.line_start(line)..self.buffer.line_end(line),
                            kind,
                            cursor.selection_range(),
                            offset,
                            "\n",
                        )
                    });
                (plan, primary)
            })
            .collect();
        self.apply_table_aware_cursor_plans(plans);
    }

    /// Select to line start for all cursors.
    pub(crate) fn multi_cursor_select_to_line_start(&mut self) {
        self.cursor.select_to_line_start(&self.buffer);
        for c in &mut self.extra_cursors {
            c.select_to_line_start(&self.buffer);
        }
        self.dedup_cursors();
    }

    /// Select to line end for all cursors.
    pub(crate) fn multi_cursor_select_to_line_end(&mut self) {
        self.cursor.select_to_line_end(&self.buffer);
        for c in &mut self.extra_cursors {
            c.select_to_line_end(&self.buffer);
        }
        self.dedup_cursors();
    }

    /// Remove duplicate extra cursors (same offset+anchor as primary or each other).
    pub(crate) fn dedup_cursors(&mut self) {
        self.extra_cursors
            .retain(|c| c.offset != self.cursor.offset || c.anchor != self.cursor.anchor);
        let mut seen = vec![(self.cursor.offset, self.cursor.anchor)];
        self.extra_cursors.retain(|c| {
            let key = (c.offset, c.anchor);
            if seen.contains(&key) {
                false
            } else {
                seen.push(key);
                true
            }
        });
    }

    fn desired_gutter_fold_reveal(&self) -> f32 {
        if self.hovering_gutter_fold_area || self.hovering_fold_line.is_some() {
            1.0
        } else {
            0.0
        }
    }

    pub(crate) fn sync_gutter_fold_reveal(&mut self, cx: &mut Context<Self>) {
        let target = self.desired_gutter_fold_reveal();
        if !self.animations_enabled() {
            if self.gutter_fold_reveal != target {
                cx.notify();
            }
            self.gutter_fold_reveal_epoch = self.gutter_fold_reveal_epoch.wrapping_add(1);
            self.gutter_fold_reveal_task = None;
            self.gutter_fold_reveal = target;
            self.gutter_fold_reveal_target = target;
            return;
        }
        if (self.gutter_fold_reveal_target - target).abs() <= 0.001 {
            return;
        }

        self.gutter_fold_reveal_target = target;
        self.gutter_fold_reveal_epoch += 1;
        let epoch = self.gutter_fold_reveal_epoch;
        let duration_ms = self.styles.self_drawn.gutter_fold_animation_ms.max(1);
        let step = (16.0 / duration_ms as f32).clamp(0.08, 1.0);

        let pane_id = self.current_pane_id();
        self.gutter_fold_reveal_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let done = this
                    .update(cx, |this, cx| {
                        this.with_pane_if_alive(pane_id, |this| {
                            if this.gutter_fold_reveal_epoch != epoch {
                                return true;
                            }

                            let diff = this.gutter_fold_reveal_target - this.gutter_fold_reveal;
                            if diff.abs() <= 0.01 {
                                this.gutter_fold_reveal = this.gutter_fold_reveal_target;
                                this.gutter_fold_reveal_task = None;
                                cx.notify();
                                return true;
                            }

                            this.gutter_fold_reveal += diff * step;
                            cx.notify();
                            false
                        })
                        .unwrap_or(true)
                    })
                    .unwrap_or(true);

                if done {
                    break;
                }

                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
            }
        }));
    }

    pub(crate) fn clear_gutter_fold_hover(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        if self.hovering_fold_line.take().is_some() {
            changed = true;
        }
        if self.hovering_gutter_fold_area {
            self.hovering_gutter_fold_area = false;
            changed = true;
        }
        if changed {
            self.sync_gutter_fold_reveal(cx);
            cx.notify();
        }
    }

    pub(crate) fn current_snapshot(&self) -> EditorSnapshot {
        EditorSnapshot {
            text: self.buffer.text().to_string(),
            cursor_offset: self.cursor.offset,
            cursor_anchor: self.cursor.anchor,
            scroll_offset: self.scroll_offset,
            extra_cursors: self
                .extra_cursors
                .iter()
                .map(|cursor| (cursor.offset, cursor.anchor))
                .collect(),
        }
    }

    pub(crate) fn restore_snapshot(&mut self, snapshot: EditorSnapshot) {
        // Snapshots store offsets, not visual boundary intent. Do not inherit
        // the current boundary when a restored offset belongs to a cell.
        self.table_boundary_caret = None;
        if !self.restore_table_source_snapshot(&snapshot.text) {
            self.buffer = Buffer::from_text(&snapshot.text);
        }
        self.cursor.offset = self.buffer.clamp_grapheme_offset(snapshot.cursor_offset);
        self.cursor.anchor = self.buffer.clamp_grapheme_offset(snapshot.cursor_anchor);
        self.extra_cursors = snapshot
            .extra_cursors
            .into_iter()
            .map(|(offset, anchor)| Cursor {
                offset: self.buffer.clamp_grapheme_offset(offset),
                anchor: self.buffer.clamp_grapheme_offset(anchor),
            })
            .collect();
        self.scroll_offset = self
            .pending_typing_scroll_guard
            .map_or(snapshot.scroll_offset, |guard| guard.scroll_offset);
        self.clear_marked_ranges();
        self.reset_cursor_visual_targeting();
        self.ime_composition_snapshot = None;
        self.dedup_cursors();
        self.reparse();
        self.scroll_to_cursor();
    }

    pub(crate) fn restore_tab_snapshot_state(&mut self, snapshot: &EditorSnapshot) {
        self.minimap_state = Default::default();
        self.table_boundary_caret = None;
        self.table_source = None;
        self.buffer = Buffer::from_text(&snapshot.text);
        self.cursor.offset = self.buffer.clamp_grapheme_offset(snapshot.cursor_offset);
        self.cursor.anchor = self.buffer.clamp_grapheme_offset(snapshot.cursor_anchor);
        self.extra_cursors = snapshot
            .extra_cursors
            .iter()
            .map(|(offset, anchor)| Cursor {
                offset: self.buffer.clamp_grapheme_offset(*offset),
                anchor: self.buffer.clamp_grapheme_offset(*anchor),
            })
            .collect();
        self.scroll_offset = snapshot.scroll_offset;
        self.clear_marked_ranges();
        self.reset_cursor_visual_targeting();
        self.ime_composition_snapshot = None;
        self.dedup_cursors();
        self.reparse();
    }

    pub(crate) fn push_undo_snapshot(&mut self, snapshot: EditorSnapshot) {
        self.commit_history_transaction();
        if let Some(index) = self.active_tab_index() {
            self.tabs[index].history.push_undo_snapshot(snapshot);
        }
        self.mark_active_tab_dirty();
    }

    pub(crate) fn checkpoint(&mut self) {
        self.ime_composition_snapshot = None;
        self.reset_typing_checkpoint_grouping();
        self.begin_history_transaction(false);
    }

    /// Records an undo checkpoint for ordinary typing, coalescing consecutive
    /// single-character insertions that happen within `UNDO_GROUP_INTERVAL` and
    /// continue contiguously from the previous edit into a single undo step.
    /// This mirrors editors like Zed, so undo reverts a "word"/burst of typing
    /// at once instead of one Latin character at a time.
    pub(crate) fn checkpoint_for_typing(&mut self, new_text: &str) {
        self.ime_composition_snapshot = None;

        let now = Instant::now();
        let start = self.cursor.offset;
        // Only plain single-character insertions (no newline, no selection or
        // multi-cursor/marked state) are eligible for grouping. Everything else
        // forces a fresh undo boundary.
        let is_groupable = new_text.chars().count() == 1
            && new_text != "\n"
            && !self.cursor.has_selection()
            && !self.has_extra_cursors()
            && self.marked_range.is_none();

        let within_interval = self
            .last_typing_checkpoint_time
            .is_some_and(|previous| now.duration_since(previous) < UNDO_GROUP_INTERVAL);
        let contiguous = self.last_typing_checkpoint_offset == Some(start);
        let word_boundary = typing_starts_undo_group(new_text);
        let coalesce = is_groupable && within_interval && contiguous && !word_boundary;

        self.begin_history_transaction(coalesce);

        if is_groupable && !word_boundary {
            self.last_typing_checkpoint_time = Some(now);
            self.last_typing_checkpoint_offset = Some(start + new_text.len());
        } else {
            self.reset_typing_checkpoint_grouping();
        }
    }

    /// Forces the next typing checkpoint to start a new undo group (e.g. after
    /// undo/redo, cursor movement, or any non-typing edit).
    pub(crate) fn reset_typing_checkpoint_grouping(&mut self) {
        self.last_typing_checkpoint_time = None;
        self.last_typing_checkpoint_offset = None;
    }

    fn current_history_view(&self) -> history_store::SnapshotViewState {
        history_store::SnapshotViewState::new(
            self.cursor.offset,
            self.cursor.anchor,
            self.scroll_offset,
            self.extra_cursors
                .iter()
                .map(|cursor| (cursor.offset, cursor.anchor))
                .collect(),
        )
    }

    fn begin_history_transaction(&mut self, merge_with_previous: bool) {
        self.commit_history_transaction();
        self.capture_typing_scroll_guard();
        self.buffer.begin_edit_recording();
        self.pending_history_transaction = Some(PendingHistoryTransaction {
            before_view: self.current_history_view(),
            merge_with_previous,
        });
    }

    pub(crate) fn commit_history_transaction(&mut self) {
        let Some(transaction) = self.pending_history_transaction.take() else {
            return;
        };
        let edits = self.buffer.finish_edit_recording();
        if edits.is_empty() {
            return;
        }
        if let Some(comparison) = &mut self.line_diff_comparison {
            comparison.apply_recorded_edits(&edits, false, self.buffer.text());
        }
        let after_view = self.current_history_view();
        if let Some(index) = self.active_tab_index() {
            self.tabs[index].history.push_undo_transaction(
                edits,
                transaction.before_view,
                after_view,
                transaction.merge_with_previous,
            );
        }
        self.mark_active_tab_dirty();
    }

    pub(crate) fn discard_history_transaction(&mut self) {
        self.pending_history_transaction = None;
        self.buffer.finish_edit_recording();
    }

    pub(crate) fn copy_selection_to_clipboard(&mut self, cx: &mut Context<Self>) {
        if self
            .cursor_states_with_primary_flag()
            .iter()
            .all(|(cursor, _)| !cursor.has_selection())
        {
            let text = self.cursor_lines_clipboard_text();
            if !text.is_empty() {
                self.multi_cursor_clipboard = None;
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            return;
        }

        let texts = self.multi_cursor_selected_texts();
        if texts.is_empty() {
            return;
        }

        if texts.len() > 1 {
            let serialized_text = texts.join("\n");
            self.multi_cursor_clipboard = Some(MultiCursorClipboard {
                serialized_text: serialized_text.clone(),
                segments: texts,
            });
            cx.write_to_clipboard(ClipboardItem::new_string(serialized_text));
            return;
        }

        self.multi_cursor_clipboard = None;
        cx.write_to_clipboard(ClipboardItem::new_string(texts[0].clone()));
    }

    /// Copy the document text with markdown syntax markers stripped out. When a
    /// selection is present only that range is copied (still excluding any
    /// syntax characters that fall inside it); otherwise the whole document is
    /// copied as plain text.
    /// Formats the selection, or asks before rewriting the whole document.
    pub(crate) fn format_markdown_selection_or_prompt(&mut self, cx: &mut Context<Self>) {
        if !self.begin_content_edit(cx) {
            return;
        }
        let selection = self.cursor.selection_range();
        if selection.start != selection.end {
            self.format_markdown_range(selection, cx);
            return;
        }
        self.show_dialog(
            Dialog {
                title: crate::i18n::format_markdown_label(self.ui_language).to_string(),
                message: crate::i18n::format_whole_document_prompt(self.ui_language).to_string(),
                save_label: None,
                confirm_label: self.t(TextKey::Acknowledge).to_string(),
                cancel_label: self.t(TextKey::Cancel).to_string(),
                is_danger: false,
                action: DialogAction::FormatWholeDocument,
            },
            cx,
        );
    }

    pub(crate) fn format_whole_markdown_document(&mut self, cx: &mut Context<Self>) {
        self.format_markdown_range(0..self.buffer.len(), cx);
    }

    fn format_markdown_range(&mut self, range: std::ops::Range<usize>, cx: &mut Context<Self>) {
        let Some(source) = self.buffer.text().get(range.clone()) else {
            return;
        };
        let Some(formatted) = crate::markdown_format::format_markdown(source) else {
            return;
        };
        self.checkpoint();
        self.clear_extra_cursors();
        self.queue_non_markdown_line_display_transfer(&range, &formatted);
        self.buffer.replace(range.clone(), &formatted);
        let caret = range.start + formatted.len();
        self.cursor
            .move_to(caret.min(self.buffer.len()), &self.buffer);
        self.reparse();
        self.scroll_to_cursor();
        cx.notify();
    }

    pub(crate) fn copy_plain_text_to_clipboard(&mut self, cx: &mut Context<Self>) {
        let selection = self.cursor.selection_range();
        let (start, end) = if selection.start != selection.end {
            (selection.start, selection.end)
        } else {
            (0, self.buffer.len())
        };
        let plain = self.plain_text_in_buffer_range(start, end);
        self.context_menu = None;
        self.multi_cursor_clipboard = None;
        cx.write_to_clipboard(ClipboardItem::new_string(plain));
        cx.notify();
    }

    /// Build the plain text for the buffer byte range `[start, end)`, dropping
    /// every per-line syntax marker span (e.g. `#`, `**`, `` ` ``, `~~`, `==`,
    /// list markers) so only the rendered content remains.
    fn plain_text_in_buffer_range(&self, start: usize, end: usize) -> String {
        let mut out = String::new();
        let mut first_line = true;
        for line_idx in 0..self.buffer.line_count() {
            let line_start = self.buffer.line_start(line_idx);
            let line_content = self.buffer.line_content(line_idx);
            let line_end = line_start + line_content.len();
            if line_end < start || line_start > end {
                continue;
            }
            if !first_line {
                out.push('\n');
            }
            first_line = false;
            let syntax_spans: Vec<std::ops::Range<usize>> = self
                .decorations
                .get(line_idx)
                .map(|decoration| {
                    decoration
                        .syntax_ranges
                        .iter()
                        .map(|sr| sr.range.clone())
                        .collect()
                })
                .unwrap_or_default();
            for (offset, ch) in line_content.char_indices() {
                let abs = line_start + offset;
                if abs < start || abs >= end {
                    continue;
                }
                let in_syntax = syntax_spans
                    .iter()
                    .any(|span| offset >= span.start && offset < span.end);
                if !in_syntax {
                    out.push(ch);
                }
            }
        }
        out
    }

    fn next_code_block_copy_feedback_epoch(&mut self) -> usize {
        self.code_block_copy_feedback_epoch += 1;
        self.code_block_copy_feedback_epoch
    }

    fn code_block_group_end(&self, start_line: usize) -> Option<usize> {
        if !matches!(
            self.decorations
                .get(start_line)
                .map(|decoration| &decoration.block_type),
            Some(BlockType::CodeBlock | BlockType::CodeBlockFence)
        ) {
            return None;
        }

        let mut end_line = start_line;
        while end_line + 1 < self.decorations.len()
            && matches!(
                self.decorations[end_line + 1].block_type,
                BlockType::CodeBlock | BlockType::CodeBlockFence
            )
        {
            end_line += 1;
        }

        Some(end_line)
    }

    fn code_block_text_for_group(&self, start_line: usize) -> Option<String> {
        let end_line = self.code_block_group_end(start_line)?;
        let mut lines = Vec::new();
        for line_idx in start_line..=end_line {
            if matches!(
                self.decorations
                    .get(line_idx)
                    .map(|decoration| &decoration.block_type),
                Some(BlockType::CodeBlock)
            ) {
                lines.push(self.buffer.line_content(line_idx).to_string());
            }
        }

        Some(lines.join("\n"))
    }

    pub(crate) fn copy_code_block_group_to_clipboard(
        &mut self,
        start_line: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(text) = self.code_block_text_for_group(start_line) else {
            return;
        };

        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied_code_block_start = Some(start_line);
        let epoch = self.next_code_block_copy_feedback_epoch();
        cx.notify();

        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(CODE_BLOCK_COPY_FEEDBACK_MS))
                .await;
            this.update(cx, |this, cx| {
                if this.code_block_copy_feedback_epoch == epoch
                    && this.copied_code_block_start == Some(start_line)
                {
                    this.copied_code_block_start = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn cut_selection_to_clipboard(&mut self, cx: &mut Context<Self>) {
        if !self.begin_content_edit(cx) {
            return;
        }
        if self
            .cursor_states_with_primary_flag()
            .iter()
            .all(|(cursor, _)| !cursor.has_selection())
        {
            let text = self.cursor_lines_clipboard_text();
            let ranges = self.cursor_line_delete_ranges();
            if text.is_empty() || ranges.is_empty() {
                return;
            }
            self.checkpoint();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            let plans = self
                .cursor_states_with_primary_flag()
                .into_iter()
                .map(|(cursor, primary)| {
                    let range = ranges
                        .iter()
                        .find(|range| range.start <= cursor.offset && cursor.offset <= range.end)
                        .expect("each caret belongs to a cut line range")
                        .clone();
                    (
                        cursor,
                        primary,
                        table_cell_list_edit::Edit::new(range, String::new()),
                    )
                })
                .collect::<Vec<_>>();
            let replacements = ranges
                .iter()
                .cloned()
                .map(|range| (range, String::new()))
                .collect::<Vec<_>>();
            let folded_anchors = self.snapshot_folded_anchor_offsets();
            let fold_edits = ranges
                .into_iter()
                .map(|range| (range, 0))
                .collect::<Vec<_>>();
            self.pending_line_display_transfer = None;
            let resolved = table_cell_list_edit::apply_deletions_with_replacements(
                &mut self.buffer,
                &plans,
                &replacements,
            );
            self.restore_cursor_states(
                resolved
                    .into_iter()
                    .map(|(cursor, primary, _)| (cursor, primary))
                    .collect(),
            );
            self.remap_folded_anchor_offsets(folded_anchors, &fold_edits);
            self.multi_cursor_clipboard = None;
            self.reparse();
            self.scroll_to_cursor();
            self.pause_blinking(cx);
            return;
        }
        let texts = self.multi_cursor_selected_texts();
        if texts.is_empty() {
            return;
        }

        self.checkpoint();
        if texts.len() > 1 {
            let serialized_text = texts.join("\n");
            self.multi_cursor_clipboard = Some(MultiCursorClipboard {
                serialized_text: serialized_text.clone(),
                segments: texts,
            });
            cx.write_to_clipboard(ClipboardItem::new_string(serialized_text));
        } else {
            self.multi_cursor_clipboard = None;
            cx.write_to_clipboard(ClipboardItem::new_string(texts[0].clone()));
        }

        let plans = self
            .cursor_states_with_primary_flag()
            .into_iter()
            .map(|(cursor, primary)| {
                let edit = table_cell_list_edit::Edit::new(cursor.selection_range(), String::new());
                (cursor, primary, edit)
            })
            .collect::<Vec<_>>();
        let replacements = table_cell_list_edit::deletion_ranges(&plans)
            .into_iter()
            .map(|range| (range, String::new()))
            .collect::<Vec<_>>();
        let folded_anchors = self.snapshot_folded_anchor_offsets();
        let fold_edits = replacements
            .iter()
            .map(|(range, text)| (range.clone(), text.len()))
            .collect::<Vec<_>>();
        self.pending_line_display_transfer = None;
        let resolved = table_cell_list_edit::apply_deletions_with_replacements(
            &mut self.buffer,
            &plans,
            &replacements,
        );
        self.restore_cursor_states(
            resolved
                .into_iter()
                .map(|(cursor, primary, _)| (cursor, primary))
                .collect(),
        );
        self.remap_folded_anchor_offsets(folded_anchors, &fold_edits);
        self.reparse();
        self.pause_blinking(cx);
    }

    fn cursor_line_indices(&self) -> Vec<usize> {
        let mut lines = self
            .cursor_states_with_primary_flag()
            .into_iter()
            .map(|(cursor, _)| self.buffer.offset_to_line_col(cursor.offset).0)
            .collect::<Vec<_>>();
        lines.sort_unstable();
        lines.dedup();
        lines
    }

    fn cursor_lines_clipboard_text(&self) -> String {
        let mut text = String::new();
        for line in self.cursor_line_indices() {
            text.push_str(self.buffer.line_content(line));
            text.push('\n');
        }
        text
    }

    fn cursor_line_delete_ranges(&self) -> Vec<std::ops::Range<usize>> {
        let lines = self.cursor_line_indices();
        let mut ranges = Vec::new();
        let mut index = 0;
        while index < lines.len() {
            let first_line = lines[index];
            let mut last_line = first_line;
            while index + 1 < lines.len() && lines[index + 1] == last_line + 1 {
                index += 1;
                last_line = lines[index];
            }

            let mut start = self.buffer.line_start(first_line);
            let end = self.buffer.line_end(last_line);
            let end = if end < self.buffer.len() {
                end + 1
            } else {
                end
            };
            if end == self.buffer.len() && start == end && start > 0 {
                start -= 1;
            } else if end == self.buffer.len() && start > 0 {
                start -= 1;
            }
            ranges.push(start..end);
            index += 1;
        }
        ranges
    }

    pub(crate) fn paste_from_clipboard(&mut self, cx: &mut Context<Self>) {
        if !self.begin_content_edit(cx) {
            return;
        }
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        if self.table_cell_selection.is_some() {
            if let Some(text) = item.text() {
                self.paste_table_cell_selection(&text, true, cx);
            }
            return;
        }
        if self.table_handles.selection.is_some() {
            if let Some(text) = item.text() {
                self.paste_table_border_selection(&text, cx);
            }
            return;
        }

        match self.import_clipboard_resources(&item, cx) {
            Ok(ClipboardPasteOutcome::Consumed) => {
                return;
            }
            Ok(ClipboardPasteOutcome::NotHandled) => {}
            Err(error) => {
                let message = format!("{}: {error}", self.t(TextKey::OperationFailed));
                self.notify_error(message, cx);
                return;
            }
        }

        if let Some(text) = item.text() {
            if self.table_boundary_caret.is_some() && !self.insert_line_at_table_boundary(cx) {
                return;
            }
            if let Some(multi_cursor_clipboard) = self.multi_cursor_clipboard.as_ref()
                && multi_cursor_clipboard.serialized_text == text
                && multi_cursor_clipboard.segments.len() == 1 + self.extra_cursors.len()
            {
                let segments = multi_cursor_clipboard.segments.clone();
                self.checkpoint();
                self.apply_multi_cursor_paste_segments(&segments);
                self.reparse();
                self.scroll_to_cursor();
                self.pause_blinking(cx);
                return;
            }
            let detected_kind = self
                .active_tab_is_blank_untitled_text_editor()
                .then(|| classify_pasted_text_kind(&text))
                .flatten();
            if let Some(file_kind) = detected_kind {
                self.apply_pasted_text_file_kind_to_active_tab(file_kind);
            }
            self.insert_pasted_text(&text, cx);
        }
    }

    fn adjust_offset_for_replaced_line(
        offset: usize,
        line_start: usize,
        line_end: usize,
        leading_ws: usize,
        old_prefix_len: usize,
        new_prefix_len: usize,
        new_line_len: usize,
    ) -> usize {
        if offset <= line_start {
            return offset;
        }

        let old_line_len = line_end.saturating_sub(line_start);
        let diff = new_line_len as isize - old_line_len as isize;
        if offset >= line_end {
            return if diff >= 0 {
                offset + diff as usize
            } else {
                offset.saturating_sub((-diff) as usize)
            };
        }

        let col = offset.saturating_sub(line_start);
        let old_prefix_end = leading_ws + old_prefix_len;
        let new_prefix_end = leading_ws + new_prefix_len;
        if col <= leading_ws {
            line_start + col.min(new_line_len)
        } else if col <= old_prefix_end {
            line_start + new_prefix_end.min(new_line_len)
        } else {
            line_start + (new_prefix_end + (col - old_prefix_end)).min(new_line_len)
        }
    }

    pub(crate) fn toggle_current_line_prefix(&mut self, prefix: &str) {
        if !self.table_block_format_allowed(matches!(prefix, "- [ ] " | "- " | "1. ")) {
            return;
        }
        if self.extra_cursors.is_empty() {
            self.toggle_current_line_prefix_single(prefix);
            return;
        }
        if self.table_cursor_cell_range().is_some() {
            self.apply_single_cursor_edit_to_all_cursors(
                |this, offset, anchor| {
                    let (start_line, _) = this.buffer.offset_to_line_col(offset.min(anchor));
                    this.buffer.line_start(start_line)
                },
                |this| this.toggle_current_line_prefix_single(prefix),
            );
            return;
        }
        let mut lines = std::collections::BTreeSet::new();
        for cursor in self.all_cursors_snapshot() {
            let (start, end) = self.line_span_for_range(cursor.selection_range());
            lines.extend(start..=end);
        }
        let edits = lines
            .into_iter()
            .map(|line| {
                let content = self.buffer.line_content(line);
                let quote = markdown::blockquote_prefix_len(content);
                let body = &content[quote..];
                let trimmed = body.trim_start();
                let leading = quote + body.len() - trimmed.len();
                let old_len = Self::detect_block_prefix_len(trimmed);
                let new_prefix = if &trimmed[..old_len] == prefix {
                    ""
                } else {
                    prefix
                };
                let start = self.buffer.line_start(line) + leading;
                table_cell_list_edit::Edit::new(start..start + old_len, new_prefix.to_string())
            })
            .collect();
        let mut cursors = self.cursor_states_with_primary_flag();
        table_cell_list_edit::apply_prefix_edits(&mut self.buffer, &mut cursors, edits);
        self.restore_cursor_states(cursors);
        self.reparse();
        self.scroll_to_cursor();
    }

    fn toggle_current_line_prefix_single(&mut self, prefix: &str) {
        let selection = self.cursor.selection_range();
        if matches!(prefix, "- [ ] " | "- " | "1. ")
            && self.table_cursor_cell_range().is_some()
            && (self.table_cell_for_offset(selection.start)
                != self.table_cell_for_offset(selection.end))
        {
            return;
        }
        if matches!(prefix, "- [ ] " | "- " | "1. ")
            && let Some(cell_range) = self.table_cursor_cell_range()
            && cell_range.start <= selection.start
            && selection.end <= cell_range.end
        {
            let cell = self.buffer.text_for_range(cell_range.clone()).to_string();
            let fragment = table_cell_fragment_range(&cell, selection.start - cell_range.start);
            if selection.end - cell_range.start > fragment.end {
                return;
            }
            let segment = &cell[fragment.clone()];
            let leading = segment.len() - segment.trim_start_matches([' ', '\t']).len();
            let trimmed = &segment[leading..];
            let old_prefix = Self::detect_block_prefix_len(trimmed);
            let content = &trimmed[old_prefix..];
            let new_prefix = if trimmed.starts_with(prefix) {
                ""
            } else {
                prefix
            };
            let new_cell = format!("{}{new_prefix}{content}", &segment[..leading]);
            let segment_start = cell_range.start + fragment.start;
            let segment_end = cell_range.start + fragment.end;
            let old_content_start = segment_start + leading + old_prefix;
            let adjust = |offset| {
                Self::adjust_offset_for_replaced_line(
                    offset,
                    segment_start,
                    segment_end,
                    leading,
                    old_prefix,
                    new_prefix.len(),
                    new_cell.len(),
                )
            };
            let cursor_offset = adjust(self.cursor.offset);
            let anchor_offset = adjust(self.cursor.anchor);
            self.buffer.replace(segment_start..segment_end, &new_cell);
            self.cursor.offset = cursor_offset.min(self.buffer.len());
            self.cursor.anchor = anchor_offset.min(self.buffer.len());
            if selection.is_empty()
                && selection.start <= old_content_start
                && !new_prefix.is_empty()
            {
                self.cursor
                    .move_to(segment_start + new_cell.len(), &self.buffer);
            }
            self.reparse();
            self.scroll_to_cursor();
            return;
        }
        let selection_start = selection.start.min(selection.end);
        let selection_end = selection.start.max(selection.end);
        let (start_line, _) = self.buffer.offset_to_line_col(selection_start);
        let (mut end_line, _) = self.buffer.offset_to_line_col(selection_end);
        if selection_end > selection_start && end_line > start_line {
            let end_line_start = self.buffer.line_start(end_line);
            if selection_end == end_line_start {
                end_line = end_line.saturating_sub(1);
            }
        }

        let original_cursor_offset = self.cursor.offset;
        let original_anchor_offset = self.cursor.anchor;
        let should_snap_single_cursor_to_line_end = selection.is_empty() && start_line == end_line;
        let mut cursor_offset = self.cursor.offset;
        let mut anchor_offset = self.cursor.anchor;
        let mut forced_cursor_line_end = None;
        for line in (start_line..=end_line).rev() {
            let line_start = self.buffer.line_start(line);
            let line_end = self.buffer.line_end(line);
            let line_text = self.buffer.line_content(line).to_string();
            let quote_prefix_len = markdown::blockquote_prefix_len(&line_text);
            let body = &line_text[quote_prefix_len..];
            let trimmed = body.trim_start();
            let leading_ws = quote_prefix_len + body.len() - trimmed.len();
            let existing_prefix_len = Self::detect_block_prefix_len(trimmed);
            let existing_prefix = &trimmed[..existing_prefix_len];
            let old_content_start = line_start + leading_ws + existing_prefix_len;
            let is_adding_prefix = existing_prefix != prefix;

            let new_line = if existing_prefix == prefix {
                let body = &trimmed[existing_prefix_len..];
                let mut new_line = String::with_capacity(leading_ws + body.len());
                new_line.push_str(&line_text[..leading_ws]);
                new_line.push_str(body);
                new_line
            } else {
                let body = &trimmed[existing_prefix_len..];
                let mut new_line = String::with_capacity(leading_ws + prefix.len() + body.len());
                new_line.push_str(&line_text[..leading_ws]);
                new_line.push_str(prefix);
                new_line.push_str(body);
                new_line
            };

            cursor_offset = Self::adjust_offset_for_replaced_line(
                cursor_offset,
                line_start,
                line_end,
                leading_ws,
                existing_prefix_len,
                if existing_prefix == prefix {
                    0
                } else {
                    prefix.len()
                },
                new_line.len(),
            );
            anchor_offset = Self::adjust_offset_for_replaced_line(
                anchor_offset,
                line_start,
                line_end,
                leading_ws,
                existing_prefix_len,
                if existing_prefix == prefix {
                    0
                } else {
                    prefix.len()
                },
                new_line.len(),
            );

            if should_snap_single_cursor_to_line_end
                && line == start_line
                && is_adding_prefix
                && original_cursor_offset <= old_content_start
                && original_anchor_offset <= old_content_start
            {
                forced_cursor_line_end = Some(line_start + new_line.len());
            }

            self.buffer.replace(line_start..line_end, &new_line);
        }

        if let Some(line_end) = forced_cursor_line_end {
            cursor_offset = line_end;
            anchor_offset = line_end;
        }

        self.cursor.offset = cursor_offset.min(self.buffer.len());
        self.cursor.anchor = anchor_offset.min(self.buffer.len());
        self.reparse();
        self.scroll_to_cursor();
    }

    fn detect_block_prefix_len(trimmed: &str) -> usize {
        let task_len = task_prefix_len(trimmed);
        if task_len > 0 {
            return task_len;
        }
        // Unordered list
        if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
            return 2;
        }
        // Blockquote
        if trimmed.starts_with("> ") {
            return 2;
        }
        // Heading (# ... ###### )
        let hash_count = trimmed.bytes().take_while(|&b| b == b'#').count();
        if hash_count > 0 && hash_count <= 6 && trimmed.as_bytes().get(hash_count) == Some(&b' ') {
            return hash_count + 1;
        }
        // Ordered list: digits followed by ". "
        let digit_count = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digit_count > 0 && trimmed[digit_count..].starts_with(". ") {
            return digit_count + 2;
        }
        0
    }

    pub(crate) fn toggle_horizontal_rule_at_cursor(&mut self) {
        if !self.table_block_format_allowed(false) {
            return;
        }
        let plans: Vec<_> =
            source_input::normalize_targets(self.cursor_states_with_primary_flag(), &self.buffer)
                .into_iter()
                .map(|(cursor, primary)| (self.horizontal_rule_plan(cursor), primary))
                .collect();
        if !source_edit::validate(&self.buffer, &plans) {
            log_error!("Cannot apply conflicting Markdown rule ranges");
            return;
        }
        self.apply_source_plans(plans);
        self.reparse();
        self.scroll_to_cursor();
    }

    fn horizontal_rule_plan(&self, cursor: Cursor) -> source_edit::SourceCursorEdit {
        let line = self.buffer.offset_to_line_col(cursor.offset).0;
        let line_start = self.buffer.line_start(line);
        let line_end = self.buffer.line_end(line);
        let line_text = self.buffer.line_content(line).to_string();
        let trimmed = line_text.trim();
        let replacement = if matches!(trimmed, "---" | "***" | "___") {
            String::new()
        } else {
            "---".to_string()
        };
        let target = line_start + replacement.len();
        source_edit::SourceCursorEdit {
            range: line_start..line_end,
            text: replacement,
            cursor: Cursor {
                offset: target,
                anchor: target,
            },
        }
    }

    fn apply_single_cursor_edit_to_all_cursors(
        &mut self,
        mut edit_start_for_cursor: impl FnMut(&Self, usize, usize) -> usize,
        mut apply_single: impl FnMut(&mut Self),
    ) {
        let targets = self.collect_multi_cursor_targets_desc();
        let mut resolved = Vec::with_capacity(targets.len());

        for (offset, anchor, is_primary) in targets {
            let edit_start = edit_start_for_cursor(self, offset, anchor).min(self.buffer.len());
            self.extra_cursors.clear();
            self.cursor.offset = offset.min(self.buffer.len());
            self.cursor.anchor = anchor.min(self.buffer.len());

            let before_len = self.buffer.len();
            apply_single(self);
            let delta = self.buffer.len() as isize - before_len as isize;

            for (resolved_offset, resolved_anchor, _) in &mut resolved {
                if *resolved_offset >= edit_start {
                    *resolved_offset = apply_offset_delta(*resolved_offset, delta);
                }
                if *resolved_anchor >= edit_start {
                    *resolved_anchor = apply_offset_delta(*resolved_anchor, delta);
                }
            }

            resolved.push((
                self.cursor.offset.min(self.buffer.len()),
                self.cursor.anchor.min(self.buffer.len()),
                is_primary,
            ));
        }

        self.extra_cursors.clear();
        let mut primary_cursor = None;
        for (offset, anchor, is_primary) in resolved {
            let cursor = Cursor {
                offset: offset.min(self.buffer.len()),
                anchor: anchor.min(self.buffer.len()),
            };
            if is_primary {
                primary_cursor = Some(cursor);
            } else {
                self.extra_cursors.push(cursor);
            }
        }

        if let Some(primary_cursor) = primary_cursor {
            self.cursor = primary_cursor;
        }

        if !self.extra_cursors.is_empty() {
            self.dedup_cursors();
        }

        self.scroll_to_cursor();
    }

    pub(crate) fn set_ui_scale(&mut self, new_scale: f32, cx: &mut Context<Self>) {
        let clamped = new_scale.clamp(
            self.styles.editor.editor_scale_min,
            self.styles.editor.editor_scale_max,
        );
        if (clamped - self.ui_scale).abs() < f32::EPSILON {
            return;
        }
        if let Some(ref mut w) = self.sidebar_custom_width {
            *w = *w * (clamped / self.ui_scale);
        }
        if let Some(ref mut w) = self.file_list_custom_width {
            *w = *w * (clamped / self.ui_scale);
        }
        self.ui_scale = clamped;
        self.app_settings.ui_scale = clamped;
        self.sync_panel_display_state();
        self.sync_overlay_text_input_styles(cx);
        self.sync_control_style_metrics(cx);
        // Zooming changes the scaled font sizes, so the cached per-line layout
        // (heights, wrapping, geometry) must be rebuilt to avoid geometry drift.
        // This affects every tab, so invalidate the inactive tab caches too;
        // otherwise switching back to an editor restores a stale pre-zoom layout
        // until a line is touched.
        self.clear_all_tab_layout_caches();
        self.clamp_scroll();
        self.scroll_to_cursor();
        self.pause_blinking(cx);
        // Sync the scale editor display
        if let Some(editor) = &self.settings_ui_font_size_editor {
            let current = self.ui_scale;
            editor.update(cx, |ti, cx| {
                let display = format!("{:.1}", current);
                if ti.text() != display {
                    ti.set_text(&display, cx);
                }
            });
        }
        cx.notify();
    }

    pub(crate) fn selected_line_span(&self) -> (usize, usize) {
        self.line_span_for_range(self.cursor.selection_range())
    }

    pub(crate) fn list_indent_width_for_line(&self, line: usize) -> Option<usize> {
        list_indent_width_for_source(
            &self.markdown_edit_decoration(line)?,
            self.buffer.line_content(line),
        )
    }

    pub(super) fn markdown_edit_decoration(&self, line: usize) -> Option<LineDecoration> {
        self.with_canonical_markdown_decorations(|decorations| decorations.get(line).cloned())
    }

    pub(super) fn prepare_markdown_format_context(&mut self) {
        if !self.uses_lazy_markdown_decorations() {
            return;
        }
        for cursor in self.all_cursors_snapshot() {
            let (start, end) = self.line_span_for_range(cursor.selection_range());
            self.ensure_lazy_markdown_decorations(start..end + 1);
        }
    }

    pub(crate) fn normalize_ordered_lists_in_line_span(
        &mut self,
        start_line: usize,
        end_line: usize,
    ) {
        if self.buffer.line_count() == 0 {
            return;
        }

        let first_line = start_line.saturating_sub(1);
        let last_line = (end_line + 1).min(self.buffer.line_count().saturating_sub(1));
        for line in first_line..=last_line {
            self.normalize_ordered_list_near_line(line, false);
        }
    }

    pub(crate) fn normalize_ordered_lists_near_all_cursors(
        &mut self,
        preserve_current_number: bool,
    ) {
        let mut lines: Vec<usize> = self
            .all_cursors_snapshot()
            .into_iter()
            .map(|cursor| {
                self.buffer
                    .offset_to_line_col(cursor.offset.min(cursor.anchor))
                    .0
            })
            .collect();
        lines.sort_unstable();
        lines.dedup();

        for line in lines {
            self.normalize_ordered_list_near_line(line, preserve_current_number);
        }
    }

    pub(crate) fn indent_selected_list_lines(&mut self) {
        let (lines, _, has_list_line) = self.collect_line_indices_for_block_indent();
        if !has_list_line {
            return;
        }
        let line_widths = self.resolved_list_indent_widths(&lines);
        self.indent_line_indices_with_widths(&line_widths);
        if let (Some(first_line), Some(last_line)) = (lines.first().copied(), lines.last().copied())
        {
            self.normalize_ordered_lists_in_line_span(first_line, last_line);
            self.reparse();
        }
    }

    pub(crate) fn unindent_selected_list_lines(&mut self) {
        let (lines, _, has_list_line) = self.collect_line_indices_for_block_indent();
        if !has_list_line {
            return;
        }
        let line_widths = self.resolved_list_indent_widths(&lines);
        self.unindent_line_indices_with_widths(&line_widths);
        if let (Some(first_line), Some(last_line)) = (lines.first().copied(), lines.last().copied())
        {
            self.normalize_ordered_lists_in_line_span(first_line, last_line);
            self.reparse();
        }
    }

    pub(crate) fn toggle_checkbox(&mut self, line: usize) {
        if self.active_tab_is_read_only() {
            return;
        }
        if let Some(decoration) = self.decorations.get(line)
            && (decoration.front_matter.is_some()
                || decoration
                    .table_info
                    .as_ref()
                    .is_some_and(|table| table.is_front_matter))
        {
            if let Some((range, replacement)) =
                front_matter_boolean_edit(&self.buffer, decoration, line)
            {
                self.queue_non_markdown_line_display_transfer(&range, replacement);
                self.buffer.replace(range.clone(), replacement);
                remap_source_edit_positions(
                    &mut self.cursor,
                    &mut self.extra_cursors,
                    &mut self.marked_range,
                    &mut self.extra_marked_ranges,
                    &mut self.wrap_boundary_affinity,
                    &range,
                    replacement.len(),
                );
            }
            return;
        }
        let line_content = self.buffer.line_content(line).to_string();
        let line_start = self.buffer.line_start(line);
        if let Some((range, replacement)) = task_checkbox_edit(&line_content) {
            self.buffer.replace(
                line_start + range.start..line_start + range.end,
                replacement,
            );
        }
    }

    pub(crate) fn toggle_table_cell_checkbox(
        &mut self,
        table: usize,
        visual_row: usize,
        col: usize,
        cell_offset: usize,
    ) -> bool {
        let Some(line) = self.table_source_line_for_visual_row(table, visual_row) else {
            return false;
        };
        let Some(info) = self
            .decorations
            .get(line)
            .and_then(|dec| dec.table_info.as_ref())
        else {
            return false;
        };
        if col >= info.cells.len() || col >= info.cell_ranges.len() {
            return false;
        }
        let (cell, range) =
            table_cell_render::content_with_range(info, self.buffer.line_content(line), col);
        let Some((relative, replacement)) = table_task_checkbox_edit_at(&cell, cell_offset) else {
            return false;
        };
        let offset = self.buffer.line_start(line) + range.start + relative;
        self.buffer.replace(offset..offset + 1, replacement);
        true
    }

    pub(crate) fn toggle_code_block_format(&mut self) {
        if !self.table_block_format_allowed(false) {
            return;
        }
        let plans: Vec<_> =
            source_input::normalize_targets(self.cursor_states_with_primary_flag(), &self.buffer)
                .into_iter()
                .map(|(cursor, primary)| {
                    let edit = self
                        .code_block_unwrap_plan(cursor)
                        .unwrap_or_else(|| self.code_block_wrap_plan(cursor));
                    (edit, primary)
                })
                .collect();
        if !source_edit::validate(&self.buffer, &plans) {
            log_error!("Cannot apply conflicting Markdown code block ranges");
            return;
        }
        self.apply_source_plans(plans);
        self.reparse();
        self.scroll_to_cursor();
    }

    fn code_block_wrap_plan(&self, cursor: Cursor) -> source_edit::SourceCursorEdit {
        let selection = cursor.selection_range();
        let (start_line, end_line) = self.line_span_for_range(selection.clone());
        let block_start = self.buffer.line_start(start_line);
        let block_end = if end_line + 1 < self.buffer.line_count() {
            self.buffer.line_start(end_line + 1)
        } else {
            self.buffer.len()
        };
        let block_text = self.buffer.text()[block_start..block_end].to_string();
        let has_blank_line_before = start_line == 0
            || self
                .buffer
                .line_content(start_line.saturating_sub(1))
                .trim()
                .is_empty();
        let has_blank_line_after = end_line + 1 < self.buffer.line_count()
            && self.buffer.line_content(end_line + 1).trim().is_empty();
        let leading_gap = if has_blank_line_before { "" } else { "\n" };
        let trailing_gap = if has_blank_line_after { "" } else { "\n\n" };
        let replacement = if block_text.ends_with('\n') {
            format!("{leading_gap}```bash\n{block_text}```{trailing_gap}")
        } else {
            format!("{leading_gap}```bash\n{block_text}\n```{trailing_gap}")
        };
        let prefix_len = "```bash\n".len();
        let body_start = block_start + leading_gap.len() + prefix_len;
        let replaced_len = block_end.saturating_sub(block_start);
        let replacement_len = replacement.len();
        let adjust_offset = |offset: usize| {
            if offset < block_start {
                offset
            } else if offset <= block_end {
                body_start + (offset - block_start).min(block_text.len())
            } else if replacement_len >= replaced_len {
                offset + (replacement_len - replaced_len)
            } else {
                offset.saturating_sub(replaced_len - replacement_len)
            }
        };

        let cursor = if selection.is_empty() {
            let target = adjust_offset(cursor.offset).max(body_start);
            Cursor {
                offset: target,
                anchor: target,
            }
        } else {
            Cursor {
                anchor: adjust_offset(cursor.anchor),
                offset: adjust_offset(cursor.offset),
            }
        };
        source_edit::SourceCursorEdit {
            range: block_start..block_end,
            text: replacement,
            cursor,
        }
    }

    fn code_block_unwrap_plan(&self, cursor: Cursor) -> Option<source_edit::SourceCursorEdit> {
        let line = self.buffer.offset_to_line_col(cursor.offset).0;
        let (fence_start, fence_end) = self.code_fence_group_range(line)?;
        if fence_end <= fence_start {
            return None;
        }
        let body_start = self.buffer.line_start(fence_start + 1);
        let body_end = self.buffer.line_start(fence_end).min(self.buffer.len());
        if body_start > body_end {
            return None;
        }
        let body = self.buffer.text()[body_start..body_end].to_string();
        let block_start = self.buffer.line_start(fence_start);
        let block_end = if fence_end + 1 < self.buffer.line_count() {
            self.buffer.line_start(fence_end + 1)
        } else {
            self.buffer.len()
        };
        let cursor = Cursor {
            anchor: block_start,
            offset: block_start + body.trim_end_matches('\n').len(),
        };
        Some(source_edit::SourceCursorEdit {
            range: block_start..block_end,
            text: body,
            cursor,
        })
    }

    /// First and last physical line of the fenced code block containing `line`.
    fn code_fence_group_range(&self, line: usize) -> Option<(usize, usize)> {
        let is_fence = |index: usize| {
            self.markdown_edit_decoration(index)
                .is_some_and(|decoration| decoration.block_type == BlockType::CodeBlockFence)
        };
        let in_block = |index: usize| {
            self.markdown_edit_decoration(index)
                .is_some_and(|decoration| {
                    matches!(
                        decoration.block_type,
                        BlockType::CodeBlock | BlockType::CodeBlockFence
                    )
                })
        };
        if !in_block(line) {
            return None;
        }
        let mut start = line;
        while start > 0 && in_block(start - 1) {
            start -= 1;
        }
        let mut end = line;
        while end + 1 < self.buffer.line_count() && in_block(end + 1) {
            end += 1;
        }
        (is_fence(start) && is_fence(end) && end > start).then_some((start, end))
    }

    pub(crate) fn apply_wrap(&mut self, prefix: &str, suffix: &str) {
        let plans: Vec<_> =
            source_input::normalize_targets(self.cursor_states_with_primary_flag(), &self.buffer)
                .into_iter()
                .map(|(cursor, primary)| (self.markdown_wrap_plan(cursor, prefix, suffix), primary))
                .collect();
        if !source_edit::validate(&self.buffer, &plans) {
            log_error!("Cannot apply conflicting Markdown format ranges");
            return;
        }
        self.apply_source_plans(plans);
        self.reparse();
        self.scroll_to_cursor();
    }

    fn markdown_wrap_plan(
        &self,
        cursor: Cursor,
        prefix: &str,
        suffix: &str,
    ) -> source_edit::SourceCursorEdit {
        let reversed = cursor.offset < cursor.anchor;
        let offset = cursor.offset;
        let (line, col) = self.buffer.offset_to_line_col(offset);
        let line_content = self.buffer.line_content(line).to_string();

        // Try to find an enclosing inline span the cursor/selection is in
        if let Some(dec) = self.markdown_edit_decoration(line) {
            let spans = match prefix {
                "==" => Some(&dec.highlight_spans),
                "^" => Some(&dec.superscript_spans),
                "~" => Some(&dec.subscript_spans),
                _ => None,
            };
            if let Some(span) = spans.and_then(|spans| {
                spans
                    .iter()
                    .filter(|span| {
                        let start =
                            self.buffer.line_start(line) + span.start.saturating_sub(prefix.len());
                        let end = self.buffer.line_start(line) + span.end + suffix.len();
                        let selection = cursor.selection_range();
                        selection.start >= start && selection.end <= end
                    })
                    .min_by_key(|span| span.end - span.start)
            }) {
                let start = self.buffer.line_start(line) + span.start.saturating_sub(prefix.len());
                let end = self.buffer.line_start(line) + span.end + suffix.len();
                if self.buffer.text().get(start..start + prefix.len()) == Some(prefix)
                    && self.buffer.text().get(end - suffix.len()..end) == Some(suffix)
                {
                    let text = self
                        .buffer
                        .text_for_range(start + prefix.len()..end - suffix.len())
                        .to_string();
                    let inner_end = start + text.len();
                    return source_edit::SourceCursorEdit {
                        range: start..end,
                        text,
                        cursor: Cursor {
                            anchor: if reversed { inner_end } else { start },
                            offset: if reversed { start } else { inner_end },
                        },
                    };
                }
            }
            let enclosing = dec
                .inline_spans
                .iter()
                .filter_map(|span| {
                    let kind_prefix_len = match span.kind {
                        crate::markdown::InlineKind::Bold => 2,
                        crate::markdown::InlineKind::Italic => 1,
                        crate::markdown::InlineKind::Strikethrough => 2,
                        crate::markdown::InlineKind::Underline => 2,
                        crate::markdown::InlineKind::InlineCode => 1,
                        _ => return None,
                    };
                    let marker_start = span.range.start.saturating_sub(kind_prefix_len);
                    let marker_end = (span.range.end + kind_prefix_len).min(line_content.len());
                    let contains_cursor = if cursor.has_selection() {
                        let sel = cursor.selection_range();
                        let line_start = self.buffer.line_start(line);
                        let sel_start_col = sel.start.saturating_sub(line_start);
                        let sel_end_col = sel.end.saturating_sub(line_start);
                        sel_start_col >= marker_start && sel_end_col <= marker_end
                    } else {
                        col >= marker_start && col <= marker_end
                    };

                    contains_cursor.then_some((marker_end - marker_start, span))
                })
                .min_by_key(|(span_len, _)| *span_len)
                .map(|(_, span)| span);

            if let Some(span) = enclosing.cloned() {
                let (existing_prefix, existing_suffix) = match span.kind {
                    crate::markdown::InlineKind::Bold => ("**", "**"),
                    crate::markdown::InlineKind::Italic => ("*", "*"),
                    crate::markdown::InlineKind::Strikethrough => ("~~", "~~"),
                    crate::markdown::InlineKind::Underline => ("++", "++"),
                    crate::markdown::InlineKind::InlineCode => ("`", "`"),
                    _ => unreachable!(),
                };
                let marker_start = span.range.start.saturating_sub(existing_prefix.len());
                let marker_end = (span.range.end + existing_suffix.len()).min(line_content.len());
                if marker_start + existing_prefix.len() <= line_content.len()
                    && line_content[marker_start..].starts_with(existing_prefix)
                    && marker_end >= existing_suffix.len()
                    && line_content[marker_end - existing_suffix.len()..marker_end]
                        .ends_with(existing_suffix)
                {
                    let line_start = self.buffer.line_start(line);
                    let sel_start = line_start + marker_start;
                    let sel_end = line_start + marker_end;
                    let inner_start = sel_start + existing_prefix.len();
                    let inner_end = sel_end - existing_suffix.len();
                    let inner = self
                        .buffer
                        .text_for_range(inner_start..inner_end)
                        .to_string();
                    let new_start = sel_start;
                    let new_end = sel_start + inner.len();
                    if existing_prefix == prefix && existing_suffix == suffix {
                        return source_edit::SourceCursorEdit {
                            range: sel_start..sel_end,
                            text: inner,
                            cursor: Cursor {
                                anchor: if reversed { new_end } else { new_start },
                                offset: if reversed { new_start } else { new_end },
                            },
                        };
                    } else {
                        let replacement = format!("{prefix}{inner}{suffix}");
                        let new_start2 = new_start + prefix.len();
                        let new_end2 = new_start2 + inner.len();
                        return source_edit::SourceCursorEdit {
                            range: sel_start..sel_end,
                            text: replacement,
                            cursor: Cursor {
                                anchor: if reversed { new_end2 } else { new_start2 },
                                offset: if reversed { new_start2 } else { new_end2 },
                            },
                        };
                    }
                }
            }
        }

        let range = cursor.selection_range();
        let selected = self.buffer.text_for_range(range.clone()).to_string();
        let (replacement, new_start, new_end) = if range.is_empty() {
            (
                format!("{prefix}{suffix}"),
                range.start + prefix.len(),
                range.start + prefix.len(),
            )
        } else if selected.starts_with(prefix)
            && selected.ends_with(suffix)
            && selected.len() >= prefix.len() + suffix.len()
        {
            let inner = selected[prefix.len()..selected.len() - suffix.len()].to_string();
            let end = range.start + inner.len();
            (inner, range.start, end)
        } else {
            (
                format!("{prefix}{selected}{suffix}"),
                range.start + prefix.len(),
                range.end + prefix.len(),
            )
        };
        source_edit::SourceCursorEdit {
            range,
            text: replacement,
            cursor: Cursor {
                anchor: if reversed { new_end } else { new_start },
                offset: if reversed { new_start } else { new_end },
            },
        }
    }

    pub(crate) fn apply_heading(&mut self, level: u8) {
        if !self.table_block_format_allowed(false) {
            return;
        }
        if level != 0
            && self.extra_cursors.is_empty()
            && self.selected_line_span().0 == self.selected_line_span().1
        {
            self.apply_heading_single(level);
            return;
        }
        let mut lines = std::collections::BTreeSet::new();
        for cursor in self.all_cursors_snapshot() {
            let (start, end) = self.line_span_for_range(cursor.selection_range());
            lines.extend(start..=end);
        }
        let edits = lines
            .into_iter()
            .filter_map(|line| {
                let content = self.buffer.line_content(line);
                let quote = markdown::blockquote_prefix_len(content);
                let body = &content[quote..];
                let indent = body.len() - body.trim_start_matches([' ', '\t']).len();
                let body = &body[indent..];
                let hashes = body.bytes().take_while(|byte| *byte == b'#').count();
                let old_len =
                    if (1..=6).contains(&hashes) && body.as_bytes().get(hashes) == Some(&b' ') {
                        hashes + 1
                    } else {
                        0
                    };
                let prefix = if level == 0 || hashes == level as usize && old_len > 0 {
                    String::new()
                } else {
                    format!("{} ", "#".repeat(level as usize))
                };
                let start = self.buffer.line_start(line) + quote + indent;
                (old_len > 0 || !prefix.is_empty())
                    .then(|| table_cell_list_edit::Edit::new(start..start + old_len, prefix))
            })
            .collect();
        let mut cursors = self.cursor_states_with_primary_flag();
        table_cell_list_edit::apply_prefix_edits(&mut self.buffer, &mut cursors, edits);
        self.restore_cursor_states(cursors);
        self.reparse();
        self.scroll_to_cursor();
    }

    fn apply_heading_single(&mut self, level: u8) {
        let (line, _) = self.buffer.offset_to_line_col(self.cursor.offset);
        let line_start = self.buffer.line_start(line);
        let line_end = self.buffer.line_end(line);
        let line_text = self.buffer.line_content(line).to_string();
        let quote_prefix_len = markdown::blockquote_prefix_len(&line_text);
        let body = &line_text[quote_prefix_len..];
        let body_indent = body.len() - body.trim_start_matches([' ', '\t']).len();
        let prefix_len = quote_prefix_len + body_indent;
        let preserved_prefix = &line_text[..prefix_len];
        let body = &line_text[prefix_len..];
        let target_prefix = format!("{} ", "#".repeat(level as usize));
        let (replacement, new_cursor) = if body.starts_with(&target_prefix) {
            (
                format!("{preserved_prefix}{}", &body[target_prefix.len()..]),
                line_start + prefix_len,
            )
        } else {
            let stripped = body.trim_start_matches('#');
            let existing_hashes = body.len() - stripped.len();
            let content = if existing_hashes > 0 {
                stripped.strip_prefix(' ').unwrap_or(stripped)
            } else {
                body
            };
            (
                format!("{preserved_prefix}{target_prefix}{content}"),
                line_start + prefix_len + target_prefix.len(),
            )
        };
        self.buffer.replace(line_start..line_end, &replacement);
        self.cursor.move_to(new_cursor, &self.buffer);
        self.reparse();
        self.scroll_to_cursor();
    }

    pub(crate) fn move_cursor_to_first_line_end(&mut self) {
        let mut target_line = 0;
        while target_line + 1 < self.buffer.line_count()
            && self
                .decorations
                .get(target_line)
                .and_then(|decoration| decoration.table_info.as_ref())
                .is_some_and(|table_info| table_info.is_front_matter)
        {
            target_line += 1;
        }
        let target = self.buffer.line_end(target_line).min(self.buffer.len());
        self.cursor.move_to(target, &self.buffer);
        self.scroll_to_cursor();
    }

    pub(crate) fn insert_sidebar_items_as_wiki_links(
        &mut self,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) {
        if !self.active_tab_is_markdown() || paths.is_empty() || !self.begin_content_edit(cx) {
            return;
        }

        let range = self.cursor.selection_range();
        let selected_text = self.buffer.text_for_range(range.clone()).to_string();
        let pane_id = self.current_pane_id();
        let tab_id = self.active_tab_id.clone();
        let root = self.sidebar_root.clone();
        let source = self
            .current_file_path
            .clone()
            .unwrap_or_else(|| root.join(".untitled.md"));
        let policy = self.app_settings.workspace_link_policy();
        let paths = paths.to_vec();
        cx.spawn(async move |this, cx| {
            let links = crate::platform::fs_task::run_anyhow(
                "Create workspace links",
                root.clone(),
                move || {
                    let index = attachments::WorkspaceLinkIndex::build(&root);
                    crate::platform::fs_task::check_deadline()?;
                    paths
                        .iter()
                        .map(|path| {
                            crate::platform::fs_task::check_deadline()?;
                            policy.reference_for(
                                &root,
                                &source,
                                path,
                                is_image_path(path),
                                Some(&index),
                            )
                        })
                        .collect::<anyhow::Result<Vec<_>>>()
                },
            )
            .await;
            let links = match links {
                Ok(links) => links,
                Err(error) => {
                    this.update(cx, |editor, cx| {
                        editor.notify_diagnostic(format!("{error:#}"), cx)
                    })
                    .ok();
                    return;
                }
            };
            if links.is_empty() {
                return;
            }
            let insertion = links.join("\n");
            this.update(cx, |editor, cx| {
                editor.with_pane_if_alive(pane_id, |editor| {
                    if editor.active_tab_id != tab_id
                        || editor.cursor.selection_range() != range
                        || range.end > editor.buffer.len()
                        || editor.buffer.text_for_range(range.clone()) != selected_text
                    {
                        return;
                    }
                    editor.checkpoint();
                    let new_offset = range.start + insertion.len();
                    editor.buffer.replace(range, &insertion);
                    editor.cursor.move_to(new_offset, &editor.buffer);
                    editor.reparse();
                    editor.scroll_to_cursor();
                    editor.pause_blinking(cx);
                    editor.mark_active_tab_dirty();
                    if editor.focused_pane_id == pane_id {
                        editor.request_editor_focus(cx);
                    }
                });
            })
            .ok();
        })
        .detach();
    }

    // ── Table context menu operations ──────────────────────────────

    fn table_lines_for_block(
        &self,
        table_start_line: usize,
    ) -> Option<(usize, usize, Vec<String>)> {
        let dec = self.decorations.get(table_start_line)?;
        let ti = dec.table_info.as_ref()?;
        let start = ti.table_start_line;
        let end = ti.table_end_line;
        let lines: Vec<String> = (start..end)
            .map(|l| self.buffer.line_content(l).to_string())
            .collect();
        Some((start, end, lines))
    }

    pub(crate) fn block_is_front_matter(&self, table_start_line: usize) -> bool {
        self.decorations
            .get(table_start_line)
            .and_then(|dec| dec.table_info.as_ref())
            .is_some_and(|ti| ti.is_front_matter)
    }

    fn replace_table_block(
        &mut self,
        table_start: usize,
        table_end: usize,
        new_lines: &[String],
        cx: &mut Context<Self>,
    ) {
        let text_start = self.buffer.line_start(table_start);
        let text_end = self.buffer.line_end(table_end.saturating_sub(1));
        let new_text = new_lines.join("\n");
        self.ime_composition_snapshot = None;
        self.checkpoint();
        let replaced_range = text_start..text_end;
        self.queue_non_markdown_line_display_transfer(&replaced_range, &new_text);
        remap_source_edit_positions(
            &mut self.cursor,
            &mut self.extra_cursors,
            &mut self.marked_range,
            &mut self.extra_marked_ranges,
            &mut self.wrap_boundary_affinity,
            &replaced_range,
            new_text.len(),
        );
        self.buffer.replace(replaced_range, &new_text);
        for cursor in std::iter::once(&mut self.cursor).chain(self.extra_cursors.iter_mut()) {
            cursor.offset = self.buffer.clamp_grapheme_offset(cursor.offset);
            cursor.anchor = self.buffer.clamp_grapheme_offset(cursor.anchor);
        }
        self.invalidate_indent_guide_step_cache();
        self.reparse();
        self.commit_history_transaction();
        self.schedule_auto_save_for_active_tab(cx);
    }

    pub(crate) fn table_insert_row(
        &mut self,
        table_start_line: usize,
        visual_row: usize,
        above: bool,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        let Some((start, end, lines)) = self.table_lines_for_block(table_start_line) else {
            cx.notify();
            return;
        };
        let insert_at = if above { visual_row } else { visual_row + 1 };
        let new_lines = if self.block_is_front_matter(table_start_line) {
            crate::table_ops::insert_front_matter_row(&lines, insert_at)
        } else {
            crate::table_ops::insert_row(&lines, insert_at)
        };
        self.replace_table_block(start, end, &new_lines, cx);
        cx.notify();
    }

    pub(crate) fn table_delete_rows(
        &mut self,
        table_start_line: usize,
        visual_rows: &[usize],
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        let Some((start, end, lines)) = self.table_lines_for_block(table_start_line) else {
            cx.notify();
            return;
        };
        let new_lines = if self.block_is_front_matter(table_start_line) {
            let mut rows = lines;
            for &visual_row in visual_rows.iter().rev() {
                rows = crate::table_ops::delete_front_matter_row(&rows, visual_row);
            }
            rows
        } else {
            crate::table_ops::delete_rows_at(&lines, visual_rows)
        };
        self.replace_table_block(start, end, &new_lines, cx);
        cx.notify();
    }

    pub(crate) fn table_insert_column(
        &mut self,
        table_start_line: usize,
        col: usize,
        left: bool,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        if self.block_is_front_matter(table_start_line) {
            cx.notify();
            return;
        }
        let Some((start, end, lines)) = self.table_lines_for_block(table_start_line) else {
            cx.notify();
            return;
        };
        let insert_at = if left { col } else { col + 1 };
        let new_lines = crate::table_ops::insert_column(&lines, insert_at);
        self.replace_table_block(start, end, &new_lines, cx);
        cx.notify();
    }

    pub(crate) fn table_delete_columns(
        &mut self,
        table_start_line: usize,
        columns: &[usize],
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        if self.block_is_front_matter(table_start_line) {
            cx.notify();
            return;
        }
        let Some((start, end, lines)) = self.table_lines_for_block(table_start_line) else {
            cx.notify();
            return;
        };
        let new_lines = crate::table_ops::delete_columns_at(&lines, columns);
        self.replace_table_block(start, end, &new_lines, cx);
        cx.notify();
    }

    pub(crate) fn table_resize(
        &mut self,
        table_start_line: usize,
        data_rows: usize,
        columns: usize,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        self.table_size_hover = None;
        if self.block_is_front_matter(table_start_line) {
            cx.notify();
            return;
        }
        let Some((start, end, lines)) = self.table_lines_for_block(table_start_line) else {
            cx.notify();
            return;
        };
        let new_lines = crate::table_ops::resize_table_from_picker(&lines, data_rows, columns);
        self.replace_table_block(start, end, &new_lines, cx);
        cx.notify();
    }

    pub(crate) fn table_set_columns_alignment(
        &mut self,
        table_start_line: usize,
        columns: &[usize],
        alignment: crate::markdown::TableAlign,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        if self.block_is_front_matter(table_start_line) {
            cx.notify();
            return;
        }
        let Some((start, end, lines)) = self.table_lines_for_block(table_start_line) else {
            cx.notify();
            return;
        };
        let new_lines = crate::table_ops::set_columns_alignment(&lines, columns, alignment);
        self.replace_table_block(start, end, &new_lines, cx);
        cx.notify();
    }

    pub(crate) fn table_delete_table(&mut self, table_start_line: usize, cx: &mut Context<Self>) {
        self.context_menu = None;
        let Some((start, end, _)) = self.table_lines_for_block(table_start_line) else {
            cx.notify();
            return;
        };
        let text_start = self.buffer.line_start(start);
        let text_end = if end < self.buffer.line_count() {
            self.buffer.line_start(end)
        } else {
            self.buffer.len()
        };
        self.ime_composition_snapshot = None;
        self.checkpoint();
        let replaced_range = text_start..text_end;
        self.queue_non_markdown_line_display_transfer(&replaced_range, "");
        self.buffer.replace(replaced_range, "");
        self.cursor.offset = text_start.min(self.buffer.len());
        self.cursor.anchor = self.cursor.offset;
        self.invalidate_indent_guide_step_cache();
        self.reparse();
        self.commit_history_transaction();
        self.schedule_auto_save_for_active_tab(cx);
        cx.notify();
    }

    pub(crate) fn renumber_ordered_list_after(
        &mut self,
        start_line: usize,
        next_number: u32,
        indent: usize,
    ) -> bool {
        let mut items: Vec<(usize, usize, usize, u32)> = Vec::new();
        let mut number = next_number;
        for line in start_line.. {
            if line >= self.buffer.line_count() {
                break;
            }
            let lc = self.buffer.line_content(line).to_string();
            let lws = lc.len() - lc.trim_start_matches([' ', '\t']).len();
            if lws < indent {
                break;
            }
            if lws > indent {
                continue;
            }
            if self.ordered_list_prefix_info(line).is_none() {
                break;
            }
            let trimmed = &lc[lws..];
            let plen = markdown::ordered_list_prefix_len(trimmed);
            if plen < 2 {
                break;
            }
            let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
            let current_str = &trimmed[..digits];
            let Ok(current_number) = current_str.parse::<u32>() else {
                break;
            };
            if current_number != number {
                let num_start = self.buffer.line_start(line) + lws;
                let num_end = num_start + current_str.len();
                items.push((line, num_start, num_end, number));
            }
            number += 1;
        }
        let changed = !items.is_empty();
        for (line, num_start, num_end, new_num) in items.into_iter().rev() {
            self.buffer
                .replace(num_start..num_end, &new_num.to_string());
            if line < self.line_display_info.len() {
                self.line_display_info[line] = None;
            }
        }
        if changed {
            self.invalidate_line_geometry_cache();
        }
        changed
    }

    pub(crate) fn ordered_list_prefix_info(
        &self,
        line: usize,
    ) -> Option<(Range<usize>, usize, u32)> {
        if line >= self.buffer.line_count() {
            return None;
        }
        if !self.decorations.get(line).is_some_and(|decoration| {
            matches!(
                decoration.block_type,
                BlockType::OrderedList | BlockType::TaskList(_)
            )
        }) {
            return None;
        }

        let line_content = self.buffer.line_content(line).to_string();
        let leading_ws = line_content.len() - line_content.trim_start_matches([' ', '\t']).len();
        let trimmed = &line_content[leading_ws..];
        let prefix_len = markdown::ordered_list_prefix_len(trimmed);
        if prefix_len < 2 {
            return None;
        }

        let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        let number_text = &trimmed[..digits];
        let number = number_text.parse::<u32>().ok()?;
        let line_start = self.buffer.line_start(line);
        Some((
            line_start + leading_ws..line_start + leading_ws + prefix_len,
            leading_ws,
            number,
        ))
    }

    pub(crate) fn ordered_list_prefix_touched_by_range(
        &self,
        range: &Range<usize>,
    ) -> Option<usize> {
        let (start_line, _) = self
            .buffer
            .offset_to_line_col(range.start.min(self.buffer.len()));
        let end_probe = range
            .end
            .saturating_sub(usize::from(range.end > range.start));
        let (end_line, _) = self
            .buffer
            .offset_to_line_col(end_probe.min(self.buffer.len()));

        for line in start_line..=end_line {
            let Some((prefix_range, _, _)) = self.ordered_list_prefix_info(line) else {
                continue;
            };
            let touches = if range.is_empty() {
                range.start >= prefix_range.start && range.start <= prefix_range.end
            } else {
                range.start < prefix_range.end && range.end > prefix_range.start
            };
            if touches {
                return Some(line);
            }
        }

        None
    }

    pub(crate) fn normalize_all_ordered_lists(&mut self) -> bool {
        match normalize_ordered_list_numbers_in_buffer(&mut self.buffer) {
            Some((first_line, last_line)) => {
                // Renumbering rewrites the digits on these lines in place. Drop
                // their shaping cache entries so the next reparse (which reuses
                // the rest of the cache to stay windowed) re-shapes them with
                // the corrected numbers instead of showing stale glyphs.
                for line in first_line..=last_line {
                    if line < self.line_display_info.len() {
                        self.line_display_info[line] = None;
                    }
                }
                self.invalidate_line_geometry_cache();
                true
            }
            None => false,
        }
    }

    pub(crate) fn renumber_ordered_list_block_from(
        &mut self,
        start_line: usize,
        starting_number: u32,
        indent: usize,
    ) -> bool {
        let mut items: Vec<(usize, usize, usize, u32)> = Vec::new();
        let mut number = starting_number;
        for line in start_line.. {
            if line >= self.buffer.line_count() {
                break;
            }
            let lc = self.buffer.line_content(line).to_string();
            let lws = lc.len() - lc.trim_start_matches([' ', '\t']).len();
            if lws < indent {
                break;
            }
            if lws > indent {
                continue;
            }
            if self.ordered_list_prefix_info(line).is_none() {
                break;
            }
            let trimmed = &lc[lws..];
            let plen = markdown::ordered_list_prefix_len(trimmed);
            if plen < 2 {
                break;
            }
            let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
            let current_str = &trimmed[..digits];
            let Ok(current_number) = current_str.parse::<u32>() else {
                break;
            };
            if current_number != number {
                let num_start = self.buffer.line_start(line) + lws;
                let num_end = num_start + current_str.len();
                items.push((line, num_start, num_end, number));
            }
            number += 1;
        }

        let changed = !items.is_empty();
        for (line, num_start, num_end, new_num) in items.into_iter().rev() {
            self.buffer
                .replace(num_start..num_end, &new_num.to_string());
            if line < self.line_display_info.len() {
                self.line_display_info[line] = None;
            }
        }
        if changed {
            self.invalidate_line_geometry_cache();
        }
        changed
    }

    fn previous_ordered_list_number_before(&self, line: usize, indent: usize) -> Option<u32> {
        if line == 0 {
            return None;
        }

        for prev_line in (0..line).rev() {
            let line_content = self.buffer.line_content(prev_line).to_string();
            let trimmed = line_content.trim();
            if trimmed.is_empty() {
                break;
            }

            let leading_ws =
                line_content.len() - line_content.trim_start_matches([' ', '\t']).len();
            if leading_ws > indent {
                continue;
            }
            if leading_ws < indent {
                break;
            }

            let Some((_, prev_indent, prev_number)) = self.ordered_list_prefix_info(prev_line)
            else {
                break;
            };
            if prev_indent == indent {
                return Some(prev_number);
            }
        }

        None
    }

    pub(crate) fn normalize_ordered_list_near_line(
        &mut self,
        line: usize,
        preserve_current_number: bool,
    ) -> bool {
        let candidate_line = if self.ordered_list_prefix_info(line).is_some() {
            Some(line)
        } else if line + 1 < self.buffer.line_count()
            && self.ordered_list_prefix_info(line + 1).is_some()
        {
            Some(line + 1)
        } else {
            None
        };

        let Some(target_line) = candidate_line else {
            return false;
        };
        let Some((_, indent, current_number)) = self.ordered_list_prefix_info(target_line) else {
            return false;
        };

        if preserve_current_number {
            return self.renumber_ordered_list_after(target_line + 1, current_number + 1, indent);
        }

        let starting_number = self
            .previous_ordered_list_number_before(target_line, indent)
            .map(|prev_number| prev_number + 1)
            .unwrap_or(1);

        self.renumber_ordered_list_block_from(target_line, starting_number, indent)
    }
}

fn normalize_ordered_list_numbers_in_buffer(buffer: &mut Buffer) -> Option<(usize, usize)> {
    if buffer.line_count() == 0 {
        return None;
    }

    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut number_stack: Vec<(usize, u32)> = Vec::new();
    let mut changed_line_range: Option<(usize, usize)> = None;
    let decorations = markdown::parse_decorations(buffer.text());

    for line in 0..buffer.line_count() {
        let line_content = buffer.line_content(line);
        if line_content.trim().is_empty() {
            number_stack.clear();
            continue;
        }

        let leading_ws = line_content.len() - line_content.trim_start_matches([' ', '\t']).len();
        while number_stack
            .last()
            .is_some_and(|(indent, _)| *indent > leading_ws)
        {
            number_stack.pop();
        }

        let trimmed = &line_content[leading_ws..];
        let prefix_len = markdown::ordered_list_prefix_len(trimmed);
        let is_list = decorations.get(line).is_some_and(|decoration| {
            matches!(
                decoration.block_type,
                BlockType::OrderedList | BlockType::TaskList(_)
            )
        });
        let current_number = if is_list && prefix_len >= 2 {
            let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
            trimmed[..digits].parse::<u32>().ok()
        } else {
            None
        };

        let Some(current_number) = current_number else {
            if number_stack
                .last()
                .is_some_and(|(indent, _)| *indent == leading_ws)
            {
                number_stack.pop();
            }
            continue;
        };

        let expected_number = match number_stack.last_mut() {
            Some((indent, next_number)) if *indent == leading_ws => {
                let expected = *next_number;
                *next_number = next_number.saturating_add(1);
                expected
            }
            Some((indent, _)) if *indent < leading_ws => {
                number_stack.push((leading_ws, current_number.saturating_add(1)));
                current_number
            }
            _ => {
                number_stack.push((leading_ws, current_number.saturating_add(1)));
                current_number
            }
        };

        if current_number == expected_number {
            continue;
        }

        let number_text = &trimmed[..prefix_len - 2];
        let number_start = buffer.line_start(line) + leading_ws;
        let number_end = number_start + number_text.len();
        edits.push((number_start, number_end, expected_number.to_string()));
        changed_line_range = Some(match changed_line_range {
            Some((first, last)) => (first.min(line), last.max(line)),
            None => (line, line),
        });
    }

    for (number_start, number_end, new_number) in edits.into_iter().rev() {
        buffer.replace(number_start..number_end, &new_number);
    }
    changed_line_range
}

// ── Free functions ──────────────────────────────────────────────────

pub(crate) fn is_markdown_file(path: &Path) -> bool {
    moeka_fs::content::is_markdown_path(path)
}

fn split_external_paths(paths: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    paths
        .iter()
        .cloned()
        .partition(|path| is_markdown_file(path))
}

pub(crate) use moeka_fs::search::should_skip_path;

pub(crate) fn classify_file_kind_for_bytes(path: &Path, bytes: &[u8]) -> FileKind {
    use moeka_fs::content::{ContentKind, classify_content};
    match classify_content(path, bytes) {
        ContentKind::Pdf => return FileKind::Pdf,
        ContentKind::Markdown => return FileKind::Markdown,
        ContentKind::Image => return FileKind::Image,
        ContentKind::Binary => return FileKind::Binary,
        ContentKind::Text => {}
    }

    let first_line = String::from_utf8_lossy(
        bytes
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap_or_default(),
    );
    if let Some(syntax) = helpers::find_syntax_for_path(path, &first_line)
        && syntax.name != "Plain Text"
        && syntax.name != "Markdown"
    {
        return FileKind::Code {
            language: syntax.name.to_string(),
        };
    }

    FileKind::Text
}

pub(crate) fn file_kind_badge_text(path: &Path) -> Option<String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(file_kind_badge_text_for_name)
}

pub(crate) fn file_kind_badge_text_for_name(name: &str) -> Option<String> {
    let ext = Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| !ext.is_empty())?;
    if matches!(ext.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdx") {
        None
    } else {
        Some(ext.to_ascii_uppercase())
    }
}

pub(crate) fn file_kind_has_indicator_for_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| !ext.is_empty())
}

pub(crate) fn split_file_name_for_display(name: &str) -> (&str, Option<&str>) {
    match name.rfind('.') {
        Some(index) if index > 0 && index + 1 < name.len() => {
            (&name[..index], Some(&name[index..]))
        }
        _ => (name, None),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MarkdownNavigationTarget {
    ExternalUrl(String),
    CurrentAnchor(String),
    File {
        path: PathBuf,
        anchor: Option<String>,
    },
}

fn split_markdown_target(target: &str) -> (&str, Option<&str>) {
    match target.split_once('#') {
        Some((path, anchor)) => (path, Some(anchor)),
        None => (target, None),
    }
}

fn strip_heading_attribute_block(text: &str) -> (&str, Option<&str>) {
    let trimmed = text.trim_end();
    if !trimmed.ends_with('}') {
        return (trimmed, None);
    }

    let Some(open_brace) = trimmed.rfind('{') else {
        return (trimmed, None);
    };
    let attrs = &trimmed[open_brace + 1..trimmed.len() - 1];
    if !attrs.split_whitespace().any(|token| token.starts_with('#')) {
        return (trimmed, None);
    }

    (trimmed[..open_brace].trim_end(), Some(attrs))
}

fn slugify_heading_text(text: &str) -> String {
    let mut slug = String::new();
    let mut last_was_dash = false;

    for ch in text.trim().chars() {
        let mut appended_alnum = false;
        for lower in ch.to_lowercase() {
            if lower.is_alphanumeric() {
                slug.push(lower);
                last_was_dash = false;
                appended_alnum = true;
            }
        }

        if appended_alnum {
            continue;
        }

        if (ch.is_whitespace() || ch == '-') && !slug.is_empty() && !last_was_dash {
            slug.push('-');
            last_was_dash = true;
        }
    }

    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

fn heading_matches_anchor(raw_line: &str, anchor: &str) -> bool {
    let trimmed = raw_line.trim_start();
    if !trimmed.starts_with('#') {
        return false;
    }

    let heading_text = trimmed.trim_start_matches('#').trim_start();
    let (text_without_attrs, attrs) = strip_heading_attribute_block(heading_text);
    if let Some(attrs) = attrs
        && attrs
            .split_whitespace()
            .filter_map(|token| token.strip_prefix('#'))
            .any(|id| id == anchor)
    {
        return true;
    }

    slugify_heading_text(text_without_attrs) == anchor
}

// Worker/test helper. Render and hover paths must use lexical classification.
fn resolve_markdown_target_path(
    sidebar_root: &Path,
    current_file_path: Option<&Path>,
    target: &str,
) -> Option<PathBuf> {
    let (path_part, _) = split_markdown_target(target);
    let path_part = path_part.trim();
    if path_part.is_empty() {
        return current_file_path.map(Path::to_path_buf);
    }

    if crate::platform::fs_task::check_deadline().is_err() {
        return None;
    }
    let index = attachments::WorkspaceLinkIndex::build(sidebar_root);
    if crate::platform::fs_task::check_deadline().is_err() {
        return None;
    }
    index.resolve(current_file_path, path_part)
}

/// Refresh only parsed rows after an incremental edit or lazy viewport parse.
/// The canonical decorations stay intact for subsequent parser boundary checks.
fn source_markdown_presentation(
    mut previous: Vec<LineDecoration>,
    canonical: &[LineDecoration],
    transfer: Option<&PendingLineDisplayTransfer>,
    parsed_range: Range<usize>,
) -> Vec<LineDecoration> {
    let new_presentation = previous.is_empty();
    if !new_presentation && let Some(transfer) = transfer {
        let start = transfer.start_line.min(previous.len());
        let end = transfer
            .old_end_line_exclusive
            .min(previous.len())
            .max(start);
        previous.splice(
            start..end,
            std::iter::repeat_with(LineDecoration::default).take(
                transfer
                    .new_end_line_exclusive
                    .saturating_sub(transfer.start_line),
            ),
        );
    }
    previous.resize_with(canonical.len(), LineDecoration::default);
    previous.truncate(canonical.len());
    let range = if new_presentation {
        0..canonical.len()
    } else {
        parsed_range.start.min(canonical.len())..parsed_range.end.min(canonical.len())
    };
    for line in range {
        let mut decoration = canonical[line].clone();
        helpers::source_markdown_decoration(&mut decoration);
        previous[line] = decoration;
    }
    previous
}

pub(crate) fn parse_decorations_for_file_kind(
    text: &str,
    file_kind: &FileKind,
) -> Vec<LineDecoration> {
    match file_kind {
        FileKind::Markdown => markdown::parse_decorations(text),
        FileKind::Code { language } => plain_text_decorations(text, Some(language.clone())),
        FileKind::Text | FileKind::Image | FileKind::Pdf | FileKind::Binary => {
            plain_text_decorations(text, None)
        }
    }
}

fn plain_text_decorations(text: &str, _code_language: Option<String>) -> Vec<LineDecoration> {
    let line_count = text.lines().count().max(1);
    let line_count = if text.ends_with('\n') {
        line_count + 1
    } else {
        line_count
    };

    let decorations: Vec<LineDecoration> =
        (0..line_count).map(|_| LineDecoration::default()).collect();
    decorations
}

impl EditorView {
    fn invalidate_line_geometry_cache(&self) {
        self.line_geometry_cache_dirty.set(true);
    }

    pub(crate) fn reset_sparse_line_geometry(&self) {
        let mut cache = self.line_geometry_cache.borrow_mut();
        cache.sparse = SparseLineGeometry::default();
        if self.uses_sparse_line_geometry()
            && let Some(range) = self.collapsed_front_matter_range()
        {
            cache.sparse.ensure_dimensions(
                self.buffer.line_count(),
                self.line_height_for_block(&BlockType::Normal) as f64,
            );
            for line in fold::front_matter_fold_hidden_rows(&range) {
                cache.sparse.set_measured_height(line, 0.0);
            }
        }
    }

    fn clear_sparse_line_geometry_range(&self, range: Range<usize>) {
        let hidden = self
            .collapsed_front_matter_range()
            .map(|folded| fold::front_matter_fold_hidden_rows(&folded));
        self.line_geometry_cache
            .borrow_mut()
            .sparse
            .clear_range_preserving_fold(range, hidden);
    }

    fn invalidate_indent_guide_step_cache(&self) {
        self.indent_guide_step_cache_dirty.set(true);
    }

    fn cached_non_markdown_indent_guide_step(&self) -> usize {
        if !self.indent_guide_step_cache_dirty.get() {
            return self.indent_guide_step_cache.get();
        }

        let step = element::detect_indent_guide_step(&self.buffer, self.buffer.line_count());
        self.indent_guide_step_cache.set(step);
        self.indent_guide_step_cache_dirty.set(false);
        step
    }

    fn clear_line_display_info(&mut self) {
        self.minimap_state.clear_snapshot();
        self.last_minimap_snapshot_signature.set(None);
        self.invalidate_front_matter_control_geometry();
        self.line_display_info = LineDisplayCache::new();
        self.reset_sparse_line_geometry();
        self.invalidate_line_geometry_cache();
    }

    pub(super) fn invalidate_front_matter_control_geometry(&mut self) {
        self.front_matter_columns = None;
        if fold::front_matter_fold_range(&self.decorations, 0).is_some() {
            self.reconcile_folded_cursors();
            self.front_matter_group_geometry_dirty = true;
            self.last_stable_input_bounds = None;
            self.pending_input_bounds = None;
            self.front_matter_type_areas.clear();
            self.front_matter_text_areas.clear();
            self.front_matter_delete_areas.clear();
            self.front_matter_list_scroll_areas.clear();
        }
    }

    /// Drop every per-document structure the view still owns once its last
    /// text tab closes. Reassignment matters here: `clear()` keeps the backing
    /// allocation, which is what leaves a multi-hundred-megabyte document
    /// resident even though nothing is open.
    pub(crate) fn release_document_state(&mut self) {
        self.minimap_state = Default::default();
        self.document_mode_scroll_anchor = None;
        self.fold_scroll_guard = None;
        self.table_source = None;
        self.reset_table_handles();
        self.buffer = Buffer::from_text("");
        self.source_syntax_context.get_mut().clear();
        self.cursor.offset = 0;
        self.cursor.anchor = 0;
        self.extra_cursors = Vec::new();
        self.marked_range = None;
        self.set_decorations(vec![LineDecoration::default()]);
        self.line_display_info = LineDisplayCache::new();
        self.visible_line_geometry = Vec::new();
        *self.line_geometry_cache.borrow_mut() = LineGeometryCacheState::default();
        self.invalidate_line_geometry_cache();
        self.invalidate_indent_guide_step_cache();
        self.search_scan_task = None;
        self.search_matches = Vec::new();
        self.search_current_index = None;
        self.search_scan_complete = true;
        self.search_scan_buffer_len = 0;
        self.kill_ring = None;
        self.layout_dirty = true;
    }

    fn invalidate_line_display_info_for_line(&mut self, line: usize) {
        if let Some(info) = self.line_display_info.get_mut(line) {
            *info = None;
        }
        self.clear_sparse_line_geometry_range(line..line.saturating_add(1));
        self.layout_dirty = true;
        self.invalidate_line_geometry_cache();
    }

    fn invalidate_line_display_info_for_lines(&mut self, lines: &[usize]) {
        if lines.is_empty() {
            return;
        }
        invalidate_cached_line_entries(&mut self.line_display_info, lines);
        for &line in lines {
            self.clear_sparse_line_geometry_range(line..line.saturating_add(1));
        }
        self.invalidate_indent_guide_step_cache();
        self.layout_dirty = true;
        self.invalidate_line_geometry_cache();
    }

    /// Invalidate per-line layout in every pane and inactive tab when a global
    /// rendering parameter (UI scale, fonts, theme, line height, letter spacing)
    /// changes. Layout is rebuilt lazily when each document is rendered.
    pub(crate) fn clear_all_tab_layout_caches(&mut self) {
        self.clear_line_display_info();
        self.tab_layout_cache.clear();
        self.layout_dirty = true;
        // During a pane swap a slot can hold the focused pane's live state.
        // Invalidate every slot, including the detached placeholder, without
        // nesting with_pane or assuming that a slot's id identifies its state.
        for pane in &mut self.panes {
            pane.state.invalidate_layout_cache();
        }
    }

    pub(crate) fn clear_active_tab_layout_cache(&mut self) {
        self.clear_line_display_info();
        if let Some(tab_id) = self.active_tab_id.as_ref() {
            self.tab_layout_cache.remove(tab_id);
        }
        self.invalidate_indent_guide_step_cache();
        self.layout_dirty = true;
    }

    fn set_line_display_info(&mut self, line_display_info: LineDisplayCache) {
        self.line_display_info = line_display_info;
        self.invalidate_line_geometry_cache();
        self.maybe_trim_line_display_info_cache_after_update();
    }

    fn apply_line_display_info_updates(
        &mut self,
        line_count: usize,
        updates: Vec<(usize, Option<LineDisplayInfo>)>,
    ) {
        if self.line_display_info.len() > line_count {
            self.line_display_info.truncate(line_count);
        } else if self.line_display_info.len() < line_count {
            self.line_display_info.resize(line_count, None);
        }

        // Only invalidate the cumulative line-geometry cache when an update
        // actually changes a line's visual height. During steady scrolling the
        // window keeps re-emitting identical cached heights, and a blind
        // invalidation would force an O(n) prefix-sum rebuild every frame.
        let info_height = |info: Option<&LineDisplayInfo>| info.map(LineDisplayInfo::total_height);
        let mut geometry_changed = false;
        let sparse_geometry = self.uses_sparse_line_geometry();
        if sparse_geometry {
            self.line_geometry_cache
                .borrow_mut()
                .sparse
                .ensure_dimensions(
                    line_count,
                    self.line_height_for_block(&BlockType::Normal) as f64,
                );
        }
        for (line_idx, info) in updates {
            if line_idx < line_count {
                if !geometry_changed {
                    let old_height = info_height(self.line_display_info[line_idx].as_deref());
                    let new_height = info_height(info.as_ref());
                    geometry_changed = match (old_height, new_height) {
                        (Some(a), Some(b)) => (a - b).abs() > 0.01,
                        (None, None) => false,
                        _ => true,
                    };
                }
                if sparse_geometry && let Some(height) = info_height(info.as_ref()) {
                    self.line_geometry_cache
                        .borrow_mut()
                        .sparse
                        .set_measured_height(line_idx, height as f64);
                }
                self.line_display_info[line_idx] = info.map(Box::new);
            }
        }

        if geometry_changed {
            self.minimap_state.clear_snapshot();
            self.invalidate_line_geometry_cache();
        }
        self.maybe_trim_line_display_info_cache_after_update();
    }

    fn take_line_display_info(&mut self) -> LineDisplayCache {
        self.invalidate_line_geometry_cache();
        std::mem::take(&mut self.line_display_info)
    }

    fn set_decorations(&mut self, mut decorations: Vec<LineDecoration>) {
        if self.active_tab_uses_markdown_editor() {
            fold::decorate_empty_front_matter(&self.buffer, &mut decorations);
        }
        self.decorations = decorations;
        self.lazy_markdown_decorations = None;
        self.markdown_outline_index.borrow_mut().take();
        self.markdown_outline_build_task = None;
        self.markdown_outline_epoch = self.markdown_outline_epoch.wrapping_add(1);
        self.outline_headings_cache_dirty.set(true);
        self.invalidate_outline_layout_cache();
        self.reset_sparse_line_geometry();
        self.invalidate_line_geometry_cache();
    }

    pub(crate) fn uses_lazy_markdown_decorations(&self) -> bool {
        self.lazy_markdown_decorations.is_some()
    }

    pub(crate) fn uses_sparse_line_geometry(&self) -> bool {
        self.buffer.line_count() >= LARGE_MARKDOWN_MIN_LINES
            && self
                .active_file_kind()
                .is_some_and(FileKind::supports_text_buffer)
    }

    fn reset_lazy_markdown_decorations(&mut self) {
        let line_count = self.buffer.line_count().max(1);
        let (decorations, lazy) = new_lazy_markdown_decorations(line_count);
        self.decorations = decorations;
        self.lazy_markdown_decorations = Some(lazy);
        self.markdown_outline_index.borrow_mut().take();
        self.markdown_outline_build_task = None;
        self.markdown_outline_epoch = self.markdown_outline_epoch.wrapping_add(1);
        self.invalidate_outline_layout_cache();
        self.reset_sparse_line_geometry();
        self.invalidate_line_geometry_cache();
    }

    pub(crate) fn ensure_lazy_markdown_decorations(
        &mut self,
        range: Range<usize>,
    ) -> Option<Range<usize>> {
        self.lazy_markdown_decorations.as_ref()?;
        let canonical = self
            .source_syntax_context
            .get_mut()
            .markdown_decorations
            .take();
        let presentation =
            canonical.map(|canonical| std::mem::replace(&mut self.decorations, canonical));
        let parsed_range = parse_lazy_markdown_range(
            &self.buffer,
            &mut self.decorations,
            self.lazy_markdown_decorations.as_mut().unwrap(),
            range,
        );
        if let Some(previous) = presentation {
            let projected = source_markdown_presentation(
                previous,
                &self.decorations,
                None,
                parsed_range.clone().unwrap_or(0..0),
            );
            self.source_syntax_context.get_mut().markdown_decorations =
                Some(std::mem::replace(&mut self.decorations, projected));
        }
        let parsed_range = parsed_range?;
        for line in parsed_range.clone() {
            if line < self.line_display_info.len() {
                self.line_display_info[line] = None;
            }
        }
        self.clear_sparse_line_geometry_range(parsed_range.clone());
        self.invalidate_line_geometry_cache();
        Some(parsed_range)
    }

    pub(crate) fn begin_large_document_frame_bench_prepaint(&mut self) {
        let Some(bench) = self.large_document_frame_bench.as_mut() else {
            return;
        };
        let now = Instant::now();
        if bench.frame >= LARGE_DOCUMENT_FRAME_BENCH_WARMUP
            && let Some(last_frame) = bench.last_frame
        {
            let interval = now - last_frame;
            if bench.frame
                < LARGE_DOCUMENT_FRAME_BENCH_WARMUP + LARGE_DOCUMENT_FRAME_BENCH_SCROLL_FRAMES
            {
                bench.scroll_frame_intervals.push(interval);
            } else {
                bench.edit_frame_intervals.push(interval);
            }
        }
        bench.last_frame = Some(now);
    }

    pub(crate) fn begin_large_document_frame_work(&mut self) {
        if let Some(bench) = self.large_document_frame_bench.as_mut() {
            bench.frame_work_started = Some(Instant::now());
        }
    }

    pub(crate) fn record_large_document_syntax_viewport(&mut self, range: Range<usize>) {
        if !self.uses_lazy_markdown_decorations() {
            return;
        }
        let Some(bench) = self.large_document_frame_bench.as_mut() else {
            return;
        };
        let start = range.start.min(self.decorations.len());
        let end = range.end.min(self.decorations.len()).max(start);
        if start < 100_000 || start == end {
            return;
        }
        bench.syntax_view_samples += 1;
        let has_syntax = self.decorations[start..end].iter().any(|decoration| {
            decoration.block_type != BlockType::Normal
                || !decoration.inline_spans.is_empty()
                || !decoration.syntax_ranges.is_empty()
        });
        if !has_syntax {
            bench.syntax_view_misses += 1;
        }
    }

    pub(crate) fn end_large_document_frame_work(&mut self) {
        let Some(bench) = self.large_document_frame_bench.as_mut() else {
            return;
        };
        if bench.frame >= LARGE_DOCUMENT_FRAME_BENCH_WARMUP
            && let Some(started) = bench.frame_work_started.take()
        {
            bench.frame_work_times.push(started.elapsed());
        }
    }

    pub(crate) fn initialize_large_document_frame_bench_if_needed(&mut self) {
        if self.large_document_frame_bench.is_none()
            && self.buffer.line_count() >= LINE_DISPLAY_CACHE_TRIM_MIN_LINES
        {
            self.large_document_frame_bench = LargeDocumentFrameBench::from_env();
        }
    }

    pub(crate) fn advance_large_document_frame_bench(&mut self) -> Option<bool> {
        let Some(mut bench) = self.large_document_frame_bench.take() else {
            return None;
        };
        if let Some((scroll, height)) = bench.pending_visible_edit_scroll.take()
            && self
                .cursor_vertical_bounds()
                .is_some_and(|(top, bottom)| top >= scroll && bottom <= scroll + height)
        {
            bench.visible_edit_samples += 1;
            bench.visible_edit_max_scroll_delta = bench
                .visible_edit_max_scroll_delta
                .max((self.scroll_offset - scroll).abs());
        }
        if bench.frame
            < LARGE_DOCUMENT_FRAME_BENCH_WARMUP + LARGE_DOCUMENT_FRAME_BENCH_SCROLL_FRAMES
        {
            if bench.minimap_drag_benchmark && self.app_settings.minimap_position.is_visible() {
                self.advance_minimap_drag_benchmark(
                    bench.frame,
                    LARGE_DOCUMENT_FRAME_BENCH_WARMUP + LARGE_DOCUMENT_FRAME_BENCH_SCROLL_FRAMES,
                );
            } else {
                self.scroll_offset += self.line_height_for_block(&BlockType::Normal) * 3.0;
            }
            self.clamp_scroll();
        } else {
            self.minimap_state.cancel_drag();
            let started = Instant::now();
            let operation = (bench.frame
                - LARGE_DOCUMENT_FRAME_BENCH_WARMUP
                - LARGE_DOCUMENT_FRAME_BENCH_SCROLL_FRAMES)
                % 12;
            if (1..=5).contains(&operation) {
                self.capture_bench_edit_scroll(&mut bench);
            }
            match operation {
                0 => {
                    let edit_line = self
                        .line_at_y(self.scroll_offset + self.last_viewport_height * 0.5)
                        .min(self.buffer.line_count().saturating_sub(1));
                    let offset = self.buffer.line_start(edit_line);
                    self.cursor.move_to(offset, &self.buffer);
                    self.capture_bench_edit_scroll(&mut bench);
                    self.checkpoint();
                    self.queue_non_markdown_line_display_transfer(&(offset..offset), "x");
                    self.buffer.insert(offset, "x");
                    self.cursor.move_to(offset + 1, &self.buffer);
                    self.reparse();
                    self.commit_history_transaction();
                    bench.pending_edit_offset = Some(offset);
                    bench.character_edit_times.push(started.elapsed());
                }
                1 => {
                    let offset = bench
                        .pending_edit_offset
                        .take()
                        .unwrap_or(self.cursor.offset);
                    self.checkpoint();
                    self.queue_non_markdown_line_display_transfer(&(offset..offset + 1), "");
                    self.buffer.delete(offset..offset + 1);
                    self.cursor.move_to(offset, &self.buffer);
                    self.reparse();
                    self.commit_history_transaction();
                    bench.character_edit_times.push(started.elapsed());
                }
                2 => {
                    let offset = self.cursor.offset;
                    self.checkpoint();
                    self.queue_non_markdown_line_display_transfer(&(offset..offset), "\n");
                    let buffer_started = Instant::now();
                    self.buffer.insert(offset, "\n");
                    bench.newline_buffer_times.push(buffer_started.elapsed());
                    self.cursor.move_to(offset + 1, &self.buffer);
                    let reparse_started = Instant::now();
                    self.reparse();
                    bench.newline_reparse_times.push(reparse_started.elapsed());
                    let history_started = Instant::now();
                    self.commit_history_transaction();
                    bench.newline_history_times.push(history_started.elapsed());
                    bench.pending_newline_offset = Some(offset);
                    bench.newline_edit_times.push(started.elapsed());
                }
                3 => {
                    let offset = bench
                        .pending_newline_offset
                        .take()
                        .unwrap_or(self.cursor.offset);
                    self.checkpoint();
                    self.queue_non_markdown_line_display_transfer(&(offset..offset + 1), "");
                    let buffer_started = Instant::now();
                    self.buffer.delete(offset..offset + 1);
                    bench.newline_buffer_times.push(buffer_started.elapsed());
                    self.cursor.move_to(offset, &self.buffer);
                    let reparse_started = Instant::now();
                    self.reparse();
                    bench.newline_reparse_times.push(reparse_started.elapsed());
                    let history_started = Instant::now();
                    self.commit_history_transaction();
                    bench.newline_history_times.push(history_started.elapsed());
                    bench.newline_edit_times.push(started.elapsed());
                }
                4 => {
                    let line = self
                        .cursor_line()
                        .min(self.buffer.line_count().saturating_sub(1));
                    let start = self.buffer.line_start(line);
                    let end = self.buffer.line_end(line);
                    let delete_end = if end < self.buffer.len() {
                        end + 1
                    } else {
                        end
                    };
                    let delete_start = if start == delete_end && start > 0 {
                        start - 1
                    } else {
                        start
                    };
                    let deleted_text = self.buffer.text()[delete_start..delete_end].to_string();
                    let should_normalize_ordered_lists =
                        ordered_list_near_line(&self.decorations, line);
                    self.checkpoint();
                    self.queue_non_markdown_line_display_transfer(&(delete_start..delete_end), "");
                    let buffer_started = Instant::now();
                    self.buffer.delete(delete_start..delete_end);
                    bench
                        .delete_line_buffer_times
                        .push(buffer_started.elapsed());
                    self.cursor
                        .move_to(delete_start.min(self.buffer.len()), &self.buffer);
                    let reparse_started = Instant::now();
                    self.reparse();
                    if should_normalize_ordered_lists
                        && self.normalize_ordered_list_near_line(self.cursor_line(), false)
                    {
                        self.reparse();
                    }
                    bench
                        .delete_line_reparse_times
                        .push(reparse_started.elapsed());
                    self.commit_history_transaction();
                    bench.pending_deleted_line = Some((delete_start, deleted_text));
                    bench.delete_line_times.push(started.elapsed());
                }
                5 => {
                    if let Some((offset, deleted_text)) = bench.pending_deleted_line.take() {
                        self.checkpoint();
                        self.queue_non_markdown_line_display_transfer(
                            &(offset..offset),
                            &deleted_text,
                        );
                        self.buffer.insert(offset, &deleted_text);
                        self.cursor.move_to(
                            (offset + deleted_text.len()).min(self.buffer.len()),
                            &self.buffer,
                        );
                        self.reparse();
                        self.commit_history_transaction();
                    }
                }
                6 => {
                    self.cursor.anchor = 0;
                    self.cursor.offset = self.buffer.len();
                    bench.selection_times.push(started.elapsed());
                }
                7 => {
                    self.cursor.anchor = self.cursor.offset;
                    bench.selection_times.push(started.elapsed());
                }
                8 => {
                    self.commit_history_transaction();
                    if let Some(index) = self.active_tab_index()
                        && let Some((edits, view)) =
                            self.tabs[index].history.take_undo_transaction()
                    {
                        self.buffer.apply_edits_inverse(&edits);
                        self.cursor.offset = view.cursor_offset.min(self.buffer.len());
                        self.cursor.anchor = view.cursor_anchor.min(self.buffer.len());
                        self.reparse();
                    }
                    bench.history_times.push(started.elapsed());
                }
                9 => {
                    if let Some(index) = self.active_tab_index()
                        && let Some((edits, view)) =
                            self.tabs[index].history.take_redo_transaction()
                    {
                        self.buffer.apply_edits_forward(&edits);
                        self.cursor.offset = view.cursor_offset.min(self.buffer.len());
                        self.cursor.anchor = view.cursor_anchor.min(self.buffer.len());
                        self.reparse();
                    }
                    bench.history_times.push(started.elapsed());
                }
                10 => {
                    self.scroll_offset = self.max_scroll_offset() * 0.85;
                    bench.scrollbar_jump_times.push(started.elapsed());
                }
                _ => {
                    self.scroll_offset = self.max_scroll_offset() * 0.15;
                    bench.scrollbar_jump_times.push(started.elapsed());
                }
            }
            bench.edit_times.push(started.elapsed());
        }

        bench.frame += 1;
        let total_frames = LARGE_DOCUMENT_FRAME_BENCH_WARMUP
            + LARGE_DOCUMENT_FRAME_BENCH_SCROLL_FRAMES
            + LARGE_DOCUMENT_FRAME_BENCH_EDIT_FRAMES;
        if bench.frame < total_frames {
            self.large_document_frame_bench = Some(bench);
            return Some(true);
        }

        let percentile = |samples: &[Duration], percentile: usize| {
            let mut sorted = samples.to_vec();
            sorted.sort_unstable();
            sorted
                .get(sorted.len().saturating_sub(1) * percentile / 100)
                .copied()
                .unwrap_or_default()
                .as_secs_f64()
                * 1_000.0
        };
        let mut output = serde_json::json!({
            "scroll_frames": bench.scroll_frame_intervals.len(),
            "edit_frames": bench.edit_frame_intervals.len(),
            "buffer_lines": self.buffer.line_count(),
            "decorations": self.decorations.len(),
            "lazy_markdown": self.uses_lazy_markdown_decorations(),
            "line_display_slots": self.line_display_info.len(),
            "line_display_cached": self.line_display_info.iter().filter(|line| line.is_some()).count(),
            "scroll_frame_p50_ms": percentile(&bench.scroll_frame_intervals, 50),
            "scroll_frame_p95_ms": percentile(&bench.scroll_frame_intervals, 95),
            "scroll_frame_p99_ms": percentile(&bench.scroll_frame_intervals, 99),
            "edit_frame_p50_ms": percentile(&bench.edit_frame_intervals, 50),
            "edit_frame_p95_ms": percentile(&bench.edit_frame_intervals, 95),
            "edit_frame_p99_ms": percentile(&bench.edit_frame_intervals, 99),
            "frame_work_p50_ms": percentile(&bench.frame_work_times, 50),
            "frame_work_p95_ms": percentile(&bench.frame_work_times, 95),
            "frame_work_p99_ms": percentile(&bench.frame_work_times, 99),
            "edit_operation_p50_ms": percentile(&bench.edit_times, 50),
            "edit_operation_p95_ms": percentile(&bench.edit_times, 95),
            "edit_operation_p99_ms": percentile(&bench.edit_times, 99),
            "character_edit_p95_ms": percentile(&bench.character_edit_times, 95),
            "newline_edit_p95_ms": percentile(&bench.newline_edit_times, 95),
            "newline_buffer_p95_ms": percentile(&bench.newline_buffer_times, 95),
            "newline_reparse_p95_ms": percentile(&bench.newline_reparse_times, 95),
            "newline_history_p95_ms": percentile(&bench.newline_history_times, 95),
            "delete_line_p95_ms": percentile(&bench.delete_line_times, 95),
            "delete_line_buffer_p95_ms": percentile(&bench.delete_line_buffer_times, 95),
            "delete_line_reparse_p95_ms": percentile(&bench.delete_line_reparse_times, 95),
            "reparse_prepare_p95_ms": percentile(&bench.reparse_prepare_times, 95),
            "reparse_decorations_p95_ms": percentile(&bench.reparse_decorations_times, 95),
            "reparse_outline_p95_ms": percentile(&bench.reparse_outline_times, 95),
            "reparse_line_display_p95_ms": percentile(&bench.reparse_line_display_times, 95),
            "reparse_finalize_p95_ms": percentile(&bench.reparse_finalize_times, 95),
            "selection_update_p95_ms": percentile(&bench.selection_times, 95),
            "scrollbar_jump_p95_ms": percentile(&bench.scrollbar_jump_times, 95),
            "history_operation_p95_ms": percentile(&bench.history_times, 95),
            "syntax_view_samples": bench.syntax_view_samples,
            "syntax_view_misses": bench.syntax_view_misses,
        });
        output["minimap"] = serde_json::json!({
            "enabled": self.app_settings.minimap_position.is_visible(),
            "position": self.app_settings.minimap_position,
            "track_bounds": self.minimap_state.track_bounds().map(|bounds| [
                f32::from(bounds.left()), f32::from(bounds.top()),
                f32::from(bounds.size.width), f32::from(bounds.size.height),
            ]),
            "editor_origin": self.visible_geometry_viewport.map(|(origin, _)| [
                f32::from(origin.x), f32::from(origin.y),
            ]),
            "preparation_p95_ms": percentile(&bench.minimap_frame_times, 95),
            "preparation_p99_ms": percentile(&bench.minimap_frame_times, 99),
            "max_marks": bench.minimap_max_marks,
            "initial_text_bottom": bench.minimap_initial_text_bottom,
            "initial_capture_height": bench.minimap_initial_capture_height,
            "drag_benchmark": bench.minimap_drag_benchmark,
            "viewport_width": self.last_viewport_width,
            "viewport_height": self.last_viewport_height,
            "ui_scale": self.ui_scale,
            "source_mode": self.source_mode,
            "code_or_text": self.active_tab_is_non_markdown_text(),
            "word_wrap": self.editor_wraps_to_available_width(),
        });
        output["visible_edit_samples"] = serde_json::json!(bench.visible_edit_samples);
        output["visible_edit_max_scroll_delta_px"] =
            serde_json::json!(bench.visible_edit_max_scroll_delta);
        if let Some(parent) = bench.output_path.parent() {
            moeka_fs::local::native::create_dir_all(parent).ok();
        }
        if let Ok(file) = moeka_fs::local::native::File::create(&bench.output_path) {
            serde_json::to_writer_pretty(file, &output).ok();
        }
        Some(false)
    }

    fn capture_bench_edit_scroll(&mut self, bench: &mut LargeDocumentFrameBench) {
        let height = self.editor_visible_height();
        if self.cursor_vertical_bounds().is_some_and(|(top, bottom)| {
            top >= self.scroll_offset && bottom <= self.scroll_offset + height
        }) {
            bench.pending_visible_edit_scroll = Some((self.scroll_offset, height));
        }
        self.capture_typing_scroll_guard();
    }

    fn trim_line_display_info_cache_for_large_document(&mut self) {
        let line_count = self.line_display_info.len();
        if line_count < LINE_DISPLAY_CACHE_TRIM_MIN_LINES {
            return;
        }

        let cached_count = self
            .line_display_info
            .iter()
            .filter(|info| info.is_some())
            .count();
        if cached_count <= LINE_DISPLAY_CACHE_MAX_CACHED_LINES {
            return;
        }

        let viewport_start = self
            .line_at_y((self.scroll_offset - self.padding_top()).max(0.0))
            .min(line_count.saturating_sub(1));
        let viewport_end = self
            .line_at_y(self.scroll_offset + self.editor_visible_height() + self.padding_bottom())
            .min(line_count.saturating_sub(1));
        let visible_start = viewport_start.saturating_sub(LINE_DISPLAY_CACHE_VISIBLE_MARGIN_LINES);
        let visible_end = viewport_end
            .saturating_add(LINE_DISPLAY_CACHE_VISIBLE_MARGIN_LINES)
            .min(line_count.saturating_sub(1));
        let cursor_line = self.cursor_line().min(line_count.saturating_sub(1));
        let cursor_start = cursor_line.saturating_sub(LINE_DISPLAY_CACHE_CURSOR_MARGIN_LINES);
        let cursor_end = cursor_line
            .saturating_add(LINE_DISPLAY_CACHE_CURSOR_MARGIN_LINES)
            .min(line_count.saturating_sub(1));

        let mut pruned = false;
        for (line_idx, info) in self.line_display_info.iter_mut().enumerate() {
            let keep_visible = visible_start <= line_idx && line_idx <= visible_end;
            let keep_cursor = cursor_start <= line_idx && line_idx <= cursor_end;
            if !keep_visible && !keep_cursor && info.take().is_some() {
                pruned = true;
            }
        }

        if pruned {
            self.invalidate_line_geometry_cache();
        }
    }

    fn maybe_trim_line_display_info_cache_after_update(&mut self) {
        if self.line_display_info.len() < LINE_DISPLAY_CACHE_TRIM_MIN_LINES {
            return;
        }

        let next = self.line_display_trim_update_counter.get().wrapping_add(1);
        self.line_display_trim_update_counter.set(next);
        if next % LINE_DISPLAY_CACHE_TRIM_UPDATE_INTERVAL == 0 {
            self.trim_line_display_info_cache_for_large_document();
        }
    }

    fn queue_non_markdown_line_display_transfer(
        &mut self,
        replaced_range: &Range<usize>,
        inserted_text: &str,
    ) {
        let canonical = self
            .source_syntax_context
            .get_mut()
            .markdown_decorations
            .take();
        let presentation =
            canonical.map(|canonical| std::mem::replace(&mut self.decorations, canonical));
        self.queue_line_display_transfer(replaced_range, inserted_text);
        if let Some(presentation) = presentation {
            self.source_syntax_context.get_mut().markdown_decorations =
                Some(std::mem::replace(&mut self.decorations, presentation));
        }
    }

    fn queue_line_display_transfer(&mut self, replaced_range: &Range<usize>, inserted_text: &str) {
        self.source_syntax_context
            .get_mut()
            .invalidate_from(self.buffer.offset_to_line_col(replaced_range.start).0);
        self.pending_line_display_transfer = None;
        let Some(file_kind) = self.active_file_kind().cloned() else {
            return;
        };
        if !file_kind.supports_text_buffer() {
            return;
        }

        if !file_kind.is_markdown()
            && edit_may_change_leading_indent(&self.buffer, replaced_range, inserted_text)
        {
            self.invalidate_indent_guide_step_cache();
        }

        let (start_line, old_end_line_exclusive, new_end_line_exclusive) =
            line_display_transfer_line_bounds(&self.buffer, replaced_range, inserted_text);
        let replaced_start_line = !replaced_range.is_empty()
            && replaced_range.start <= self.buffer.line_start(start_line)
            && replaced_range.end >= self.buffer.line_end(start_line);
        let markdown_plain_decoration_transfer = file_kind.is_markdown()
            && (markdown_plain_structural_edit_is_safe(
                &self.buffer,
                &self.decorations,
                replaced_range,
                inserted_text,
                start_line,
                old_end_line_exclusive,
            ) || self.can_transfer_markdown_plain_decorations(
                inserted_text,
                start_line,
                old_end_line_exclusive,
            ));
        let (dirty_range, force_full_markdown_reparse) = if file_kind.is_markdown() {
            match self.markdown_line_display_transfer_dirty_range(
                replaced_range,
                inserted_text,
                start_line,
                old_end_line_exclusive,
                new_end_line_exclusive,
            ) {
                Some(dirty_range) => (dirty_range, false),
                None => (
                    0..self.buffer.line_count().max(new_end_line_exclusive),
                    true,
                ),
            }
        } else {
            (start_line..new_end_line_exclusive, false)
        };

        self.pending_line_display_transfer = Some(PendingLineDisplayTransfer {
            cached_lines: self.take_line_display_info(),
            folded_anchor_offsets: self
                .folded_sections
                .iter()
                .map(|&line| (line, self.buffer.line_start(line)))
                .collect(),
            folded_image_anchor_offsets: self
                .folded_image_previews
                .iter()
                .map(|&line| (line, self.buffer.line_start(line)))
                .collect(),
            fit_width_image_anchor_offsets: self
                .fit_width_image_previews
                .iter()
                .map(|&line| (line, self.buffer.line_start(line)))
                .collect(),
            start_line,
            replaced_start_line,
            fold_line_swap: None,
            replaced_start_offset: replaced_range.start.min(self.buffer.len()),
            replaced_end_offset: replaced_range.end.min(self.buffer.len()),
            inserted_len: inserted_text.len(),
            old_end_line_exclusive,
            new_end_line_exclusive,
            dirty_start_line: dirty_range.start,
            dirty_end_line_exclusive: dirty_range.end,
            markdown_plain_decoration_transfer,
            force_full_markdown_reparse,
            byte_delta: inserted_text.len() as isize
                - (replaced_range.end.saturating_sub(replaced_range.start)) as isize,
        });
    }

    /// Attempts to update `self.decorations` in place for a markdown edit by
    /// re-parsing only the affected block window, instead of re-parsing the
    /// whole document. Returns `true` on success (decorations updated); `false`
    /// means the caller must fall back to a full `parse_decorations`.
    ///
    /// Correctness relies on the spliced window producing decorations identical
    /// to a full parse. To guarantee that we (1) grow the window to blank-line
    /// block boundaries so inline spans can't be cut mid-block, (2) bail when
    /// the window would start inside a multi-line code block, and (3) bail on
    /// constructs whose parse depends on out-of-window content (reference
    /// links/footnotes, block math, front matter). Per-line ranges are stored
    /// line-relative, so only absolute line numbers and the suffix
    /// `block_preview` byte ranges need shifting (see
    /// `offset_decoration_positions`).
    fn try_incremental_markdown_decorations(
        &mut self,
        transfer: &PendingLineDisplayTransfer,
    ) -> Result<Range<usize>, &'static str> {
        if transfer.markdown_plain_decoration_transfer {
            return Err("plain_transfer");
        }
        // Move the old decorations out so the splice reuses their allocation
        // instead of cloning ~100k lines. On failure the old decorations are
        // discarded, but the caller immediately runs a full parse that rebuilds
        // them, so nothing is lost.
        let old_decorations = std::mem::take(&mut self.decorations);
        match compute_incremental_markdown_decorations(
            old_decorations,
            &self.buffer,
            transfer.new_end_line_exclusive,
            transfer.old_end_line_exclusive,
            transfer.dirty_start_line,
            transfer.dirty_end_line_exclusive,
            transfer.byte_delta,
        ) {
            Ok((new_decorations, parsed_range)) => {
                self.decorations = new_decorations;
                if self.decorations.is_empty() {
                    self.decorations.push(LineDecoration::default());
                }
                self.invalidate_line_geometry_cache();
                Ok(parsed_range)
            }
            Err(reason) => Err(reason),
        }
    }

    fn can_transfer_markdown_plain_decorations(
        &self,
        inserted_text: &str,
        start_line: usize,
        old_end_line_exclusive: usize,
    ) -> bool {
        if inserted_text.contains('\n') || old_end_line_exclusive != start_line.saturating_add(1) {
            return false;
        }

        if inserted_text.chars().any(|ch| {
            matches!(
                ch,
                '#' | '*'
                    | '_'
                    | '`'
                    | '~'
                    | '['
                    | ']'
                    | '('
                    | ')'
                    | '!'
                    | '<'
                    | '>'
                    | '|'
                    | ':'
                    | '-'
                    | '+'
                    | '='
                    | '\\'
                    | '$'
            )
        }) {
            return false;
        }

        // An ordered-list marker (`N. ` / `N) `) is built only from digits, a
        // `.`/`)` and spaces, none of which appear in the blocklist above (unlike
        // unordered markers, which trip the `-`/`*`/`+` entries). Without this
        // check, typing an ordered marker on a plain line would be treated as a
        // plain-text edit and never re-detected as a list. Transfers are queued
        // before the buffer mutation, and `ordered_list_prefix_len("1.")` is
        // enough to catch the common "type a space after the marker" case.
        let line_before_edit = self.buffer.line_content(start_line);
        let trimmed = line_before_edit.trim_start_matches([' ', '\t']);
        if crate::markdown::ordered_list_prefix_len(trimmed) > 0 {
            return false;
        }

        // A bare `-`/`*`/`+` stays plain text until its separating space arrives,
        // and a space trips none of the blocklist above, so the marker line has to
        // be re-parsed explicitly for the list to appear as soon as it is typed.
        if matches!(trimmed, "-" | "*" | "+") {
            return false;
        }

        if markdown_plain_edit_can_change_inline_delimiter_flanking(inserted_text, line_before_edit)
        {
            return false;
        }

        self.decorations
            .get(start_line)
            .is_some_and(markdown_decoration_is_plain_text)
    }

    fn markdown_line_display_transfer_dirty_range(
        &self,
        replaced_range: &Range<usize>,
        inserted_text: &str,
        start_line: usize,
        old_end_line_exclusive: usize,
        new_end_line_exclusive: usize,
    ) -> Option<Range<usize>> {
        const MARKDOWN_DIRTY_CONTEXT_LINES: usize = 8;

        let line_count = self.buffer.line_count();
        let touched_text = self.buffer.text().get(replaced_range.clone()).unwrap_or("");
        let changed_text_can_toggle_fence = inserted_text.contains("```")
            || inserted_text.contains("~~~")
            || touched_text.contains("```")
            || touched_text.contains("~~~")
            || ((inserted_text.contains('`') || touched_text.contains('`'))
                && self.markdown_context_contains(start_line, old_end_line_exclusive, "``"))
            || ((inserted_text.contains('~') || touched_text.contains('~'))
                && self.markdown_context_contains(start_line, old_end_line_exclusive, "~~"))
            || (inserted_text.contains('\n')
                && self
                    .decorations
                    .get(start_line)
                    .is_some_and(|decoration| decoration.block_type == BlockType::CodeBlockFence));
        if changed_text_can_toggle_fence {
            return None;
        }

        // Constructs whose effect can reach lines far outside the edited region
        // (reference-style link/image definitions and footnote definitions) must
        // force a full re-layout, because preserving cached shaping for distant
        // usage lines would leave them stale.
        let has_non_local_effect =
            |text: &str| text.contains("]:") || text.contains("[^") || text.contains("][");
        if has_non_local_effect(inserted_text) || has_non_local_effect(touched_text) {
            return None;
        }

        let mut dirty_start_old = start_line.saturating_sub(MARKDOWN_DIRTY_CONTEXT_LINES);
        let mut dirty_end_old = old_end_line_exclusive
            .saturating_add(MARKDOWN_DIRTY_CONTEXT_LINES)
            .min(line_count);
        let mut expanded = true;
        while expanded {
            expanded = false;
            let scan_start = dirty_start_old.min(line_count);
            let scan_end = dirty_end_old.min(line_count);
            for line_idx in scan_start..scan_end {
                let Some(decoration) = self.decorations.get(line_idx) else {
                    continue;
                };

                if matches!(decoration.block_type, BlockType::CodeBlockFence) {
                    let mut group_start = line_idx;
                    while group_start > 0
                        && matches!(
                            self.decorations
                                .get(group_start - 1)
                                .map(|decoration| &decoration.block_type),
                            Some(BlockType::CodeBlock | BlockType::CodeBlockFence)
                        )
                    {
                        group_start -= 1;
                    }

                    let mut group_end = line_idx.saturating_add(1);
                    while group_end < line_count
                        && matches!(
                            self.decorations
                                .get(group_end)
                                .map(|decoration| &decoration.block_type),
                            Some(BlockType::CodeBlock | BlockType::CodeBlockFence)
                        )
                    {
                        group_end += 1;
                    }

                    if group_start < dirty_start_old {
                        dirty_start_old = group_start;
                        expanded = true;
                    }
                    if group_end > dirty_end_old {
                        dirty_end_old = group_end;
                        expanded = true;
                    }
                }

                if let Some(table_info) = decoration.table_info.as_ref() {
                    if table_info.table_start_line < dirty_start_old {
                        dirty_start_old = table_info.table_start_line;
                        expanded = true;
                    }
                    if table_info.table_end_line > dirty_end_old {
                        dirty_end_old = table_info.table_end_line;
                        expanded = true;
                    }
                }

                if let Some(preview) = decoration.block_preview.as_ref() {
                    if preview.start_line < dirty_start_old {
                        dirty_start_old = preview.start_line;
                        expanded = true;
                    }
                    let preview_end = preview.end_line.saturating_add(1);
                    if preview_end > dirty_end_old {
                        dirty_end_old = preview_end;
                        expanded = true;
                    }
                }
            }
        }

        let dirty_start = shift_line_after_transfer(
            dirty_start_old,
            start_line,
            old_end_line_exclusive,
            new_end_line_exclusive,
        );
        let dirty_end = shift_line_after_transfer(
            dirty_end_old,
            start_line,
            old_end_line_exclusive,
            new_end_line_exclusive,
        )
        .max(new_end_line_exclusive);

        Some(dirty_start..dirty_end)
    }

    fn markdown_context_contains(
        &self,
        start_line: usize,
        old_end_line_exclusive: usize,
        needle: &str,
    ) -> bool {
        let line_count = self.buffer.line_count();
        let scan_start = start_line.saturating_sub(1);
        let scan_end = old_end_line_exclusive.saturating_add(1).min(line_count);
        (scan_start..scan_end).any(|line_idx| self.buffer.line_content(line_idx).contains(needle))
    }

    fn find_anchor_line_in_current_buffer(&self, anchor: &str) -> Option<usize> {
        let anchor = anchor.trim();
        if anchor.is_empty() {
            return None;
        }

        self.decorations
            .iter()
            .enumerate()
            .find_map(|(line_idx, decoration)| {
                matches!(decoration.block_type, BlockType::Heading(_))
                    .then(|| self.buffer.line_content(line_idx))
                    .filter(|line| heading_matches_anchor(line, anchor))
                    .map(|_| line_idx)
            })
    }

    pub(crate) fn find_footnote_definition_line(&self, label: &str) -> Option<usize> {
        self.decorations
            .iter()
            .position(|decoration| decoration.footnote_definition_label.as_deref() == Some(label))
    }

    fn reveal_line_in_current_buffer(&mut self, target_line: usize, cx: &mut Context<Self>) {
        self.scroll_to_line(target_line, cx);
        self.flash_outline_heading_line(target_line, cx);
        cx.notify();
    }

    fn resolve_markdown_navigation_target(&self, target: &str) -> Option<MarkdownNavigationTarget> {
        navigation_io::classify_target(target)
    }

    pub(crate) fn markdown_target_is_navigable(&self, target: &str) -> bool {
        match self.resolve_markdown_navigation_target(target) {
            Some(MarkdownNavigationTarget::ExternalUrl(_)) => true,
            Some(MarkdownNavigationTarget::CurrentAnchor(anchor)) => {
                self.find_anchor_line_in_current_buffer(&anchor).is_some()
            }
            Some(MarkdownNavigationTarget::File { .. }) => true,
            None => false,
        }
    }

    pub(crate) fn navigate_to_footnote_label(
        &mut self,
        label: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(target_line) = self.find_footnote_definition_line(label) else {
            return false;
        };
        self.reveal_line_in_current_buffer(target_line, cx);
        true
    }

    pub(crate) fn navigate_markdown_target(
        &mut self,
        target: &str,
        focus_editor: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(classified) = self.resolve_markdown_navigation_target(target) else {
            return false;
        };

        match classified {
            MarkdownNavigationTarget::ExternalUrl(url) => {
                if let Err(error) = crate::platform::shell::open_url(&url) {
                    self.notify_error(
                        format!("{}: {url}: {error}", self.t(TextKey::OpenFailed)),
                        cx,
                    );
                    return false;
                }
                true
            }
            MarkdownNavigationTarget::CurrentAnchor(anchor) => {
                let Some(target_line) = self.find_anchor_line_in_current_buffer(&anchor) else {
                    self.notify_error(
                        crate::i18n::MessageKey::AnchorMissing
                            .format(self.ui_language, &[("anchor", &anchor)]),
                        cx,
                    );
                    return false;
                };
                self.reveal_line_in_current_buffer(target_line, cx);
                true
            }
            MarkdownNavigationTarget::File { .. } => {
                self.schedule_markdown_navigation(target.trim().to_string(), focus_editor, cx);
                true
            }
        }
    }
}

fn editor_is_read_only(embedded_read_only: bool, _reading_mode: bool) -> bool {
    embedded_read_only
}

fn editor_can_start_content_edit(embedded_read_only: bool, supports_text_buffer: bool) -> bool {
    !embedded_read_only && supports_text_buffer
}

fn markdown_syntax_expansion_allowed(embedded_read_only: bool, reading_mode: bool) -> bool {
    !embedded_read_only && !reading_mode
}

fn edit_may_change_leading_indent(
    buffer: &Buffer,
    replaced_range: &Range<usize>,
    inserted_text: &str,
) -> bool {
    if inserted_text.contains('\n') {
        return true;
    }

    let start = replaced_range.start.min(buffer.len());
    let end = replaced_range.end.min(buffer.len());
    let (start_line, start_column) = buffer.offset_to_line_col(start);
    let (end_line, _) = buffer.offset_to_line_col(end);
    if start_line != end_line {
        return true;
    }

    let leading_bytes = buffer
        .line_content(start_line)
        .bytes()
        .take_while(|byte| matches!(byte, b' ' | b'\t'))
        .count();
    start_column < leading_bytes
        || (start_column == leading_bytes
            && inserted_text
                .as_bytes()
                .first()
                .is_some_and(|byte| matches!(byte, b' ' | b'\t')))
}

pub(crate) fn default_document_text(ui_language: UiLanguage) -> String {
    // The first window must not consult the process working directory, which
    // itself may be an unavailable remote mount.
    bundled_help_document(ui_language).to_string()
}

fn bundled_help_document(ui_language: UiLanguage) -> &'static str {
    match ui_language {
        UiLanguage::English => include_str!("../../docs/help-en.md"),
        UiLanguage::ChineseSimplified => include_str!("../../docs/help-zh-cn.md"),
        UiLanguage::ChineseTraditional => include_str!("../../docs/help-zh-tw.md"),
        UiLanguage::Japanese => include_str!("../../docs/help-ja.md"),
        UiLanguage::Korean => include_str!("../../docs/help-ko.md"),
        UiLanguage::French => include_str!("../../docs/help-fr.md"),
        UiLanguage::German => include_str!("../../docs/help-de.md"),
        UiLanguage::Spanish => include_str!("../../docs/help-es.md"),
        UiLanguage::Portuguese => include_str!("../../docs/help-pt.md"),
        UiLanguage::Russian => include_str!("../../docs/help-ru.md"),
        UiLanguage::Arabic => include_str!("../../docs/help-ar.md"),
        UiLanguage::Hindi => include_str!("../../docs/help-hi.md"),
    }
}

pub(super) fn builtin_welcome_tab(ui_language: UiLanguage) -> OpenTab {
    let initial_text = default_document_text(ui_language);
    let first_line_end = initial_text.find('\n').unwrap_or(initial_text.len());

    OpenTab {
        id: WELCOME_TAB_ID.to_string(),
        title: crate::i18n::translate(ui_language, TextKey::WelcomeTitle).to_string(),
        heading_title_cache: Default::default(),
        kind: TabKind::Editor,
        path: None,
        is_remote: false,
        remote_binding_lost: false,
        remote: None,
        file_kind: Some(FileKind::Markdown),
        editor_left_aligned: false,
        reading_mode: false,
        source_mode: false,
        source_word_wrap: true,
        snapshot: EditorSnapshot {
            text: initial_text,
            cursor_offset: first_line_end,
            cursor_anchor: first_line_end,
            scroll_offset: 0.0,
            extra_cursors: Vec::new(),
        },
        image_view: ImageViewState::default(),
        pdf_view: PdfViewState::default(),
        is_preview: false,
        is_dirty: false,
        is_deleted: false,
        is_pinned: false,
        recovery: config_store::TabRecoveryState::default(),
        history: history_store::TabHistory::new(
            Some(history_store::default_source_identity(WELCOME_TAB_ID, None)),
            Some(history_store::default_journal_path(WELCOME_TAB_ID, None)),
        ),
    }
}

pub(crate) fn classify_word_char(ch: char) -> WordCharClass {
    if ch.is_whitespace() {
        return WordCharClass::Whitespace;
    }
    let code = ch as u32;
    let is_cjk = (0x3400..=0x4DBF).contains(&code)
        || (0x4E00..=0x9FFF).contains(&code)
        || (0x3040..=0x309F).contains(&code)
        || (0x30A0..=0x30FF).contains(&code)
        || (0xAC00..=0xD7AF).contains(&code)
        || matches!(ch, '々' | '〆' | '〇' | 'ー');
    if is_cjk {
        WordCharClass::Cjk
    } else if ch.is_alphanumeric() || ch == '_' {
        WordCharClass::Word
    } else {
        WordCharClass::Other
    }
}

pub(crate) fn task_prefix_len(trimmed: &str) -> usize {
    let core_len = task_core_syntax_len(trimmed);
    if core_len > 0
        && trimmed
            .as_bytes()
            .get(core_len)
            .is_some_and(|byte| matches!(byte, b' ' | b'\t'))
    {
        core_len + 1
    } else {
        0
    }
}

pub(crate) fn task_core_syntax_len(trimmed: &str) -> usize {
    let marker_len = markdown::unordered_list_prefix_len(trimmed)
        .max(markdown::ordered_list_prefix_len(trimmed));
    if marker_len == 0
        || !trimmed
            .as_bytes()
            .get(marker_len - 1)
            .is_some_and(|byte| matches!(byte, b' ' | b'\t'))
    {
        return 0;
    }
    let checkbox = trimmed.as_bytes().get(marker_len..marker_len + 3);
    match checkbox {
        Some([b'[', b' ' | b'x' | b'X', b']']) => marker_len + 3,
        _ => 0,
    }
}

pub(crate) fn task_list_continuation(trimmed: &str) -> Option<(String, Option<u32>)> {
    if task_prefix_len(trimmed) == 0 {
        return None;
    }
    let ordered_len = markdown::ordered_list_prefix_len(trimmed);
    if ordered_len > 0 {
        let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        let number = trimmed[..digits].parse::<u32>().ok()?;
        let next = number.saturating_add(1).min(999_999_999);
        Some((
            format!("{next}{}[ ] ", &trimmed[digits..ordered_len]),
            Some(number),
        ))
    } else {
        let marker_len = markdown::unordered_list_prefix_len(trimmed);
        Some((format!("{}[ ] ", &trimmed[..marker_len]), None))
    }
}

fn task_checkbox_edit(line: &str) -> Option<(Range<usize>, &'static str)> {
    let leading = helpers::list_marker_indent(line);
    let core_len = task_core_syntax_len(&line[leading..]);
    if core_len == 0
        || line
            .as_bytes()
            .get(leading + core_len)
            .is_some_and(|byte| !matches!(byte, b' ' | b'\t' | b'\r'))
    {
        return None;
    }
    let index = leading + core_len - 2;
    let replacement = match line.as_bytes()[index] {
        b' ' => "x",
        b'x' | b'X' => " ",
        _ => return None,
    };
    Some((index..index + 1, replacement))
}

fn normalize_pasted_newlines(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('\r') {
        return std::borrow::Cow::Borrowed(text);
    }

    let mut normalized = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            normalized.push('\n');
        } else {
            normalized.push(character);
        }
    }
    std::borrow::Cow::Owned(normalized)
}

fn markdown_table_from_tsv(text: &str) -> Option<String> {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let rows = text
        .split('\n')
        .map(|line| line.split('\t').collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let column_count = rows.first()?.len();
    if rows.len() < 2 || column_count < 2 || rows.iter().any(|row| row.len() != column_count) {
        return None;
    }

    let row = |cells: &[&str]| {
        format!(
            "| {} |",
            cells
                .iter()
                .map(|cell| escape_markdown_table_cell(cell))
                .collect::<Vec<_>>()
                .join(" | ")
        )
    };

    let mut output = Vec::with_capacity(rows.len() + 1);
    output.push(row(&rows[0]));
    output.push(format!("| {} |", vec!["---"; column_count].join(" | ")));
    output.extend(rows[1..].iter().map(|cells| row(cells)));
    Some(output.join("\n"))
}

fn markdown_table_cell_from_paste(text: &str) -> String {
    text.split('\n')
        .map(escape_markdown_table_cell)
        .collect::<Vec<_>>()
        .join("<br>")
}

fn escape_markdown_table_cell(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for (index, character) in text.char_indices() {
        if character == '|' && !crate::markdown::is_escaped_at(text, index) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

fn table_cell_fragment_range(cell: &str, offset: usize) -> std::ops::Range<usize> {
    let decoration = helpers::table_cell_decoration(
        &markdown::LineDecoration::default(),
        cell,
        &(0..cell.len()),
    );
    decoration
        .table_cell_fragments
        .iter()
        .rev()
        .find(|fragment| fragment.range.start <= offset)
        .map_or(0..cell.len(), |fragment| fragment.range.clone())
}

fn table_task_checkbox_edit_at(cell: &str, offset: usize) -> Option<(usize, &'static str)> {
    let fragment = table_cell_fragment_range(cell, offset);
    let segment_start = fragment.start;
    let segment = &cell[fragment];
    let leading = helpers::list_marker_indent(segment);
    if task_prefix_len(&segment[leading..]) == 0 {
        return None;
    }
    let (range, replacement) = task_checkbox_edit(segment)?;
    Some((segment_start + range.start, replacement))
}

#[cfg(test)]
mod tests {
    use crate::markdown;

    #[test]
    fn lazy_markdown_repairs_stale_rows_before_parsing_appended_long_document() {
        let mut buffer = crate::buffer::Buffer::from_text(&"paragraph\n\n".repeat(80_342));
        let (mut rows, mut lazy) = super::new_lazy_markdown_decorations(buffer.line_count());
        assert_eq!(rows.len(), 160_685);
        super::parse_lazy_markdown_range(&buffer, &mut rows, &mut lazy, 0..128);
        buffer.insert(buffer.len(), &"# Added\n\n".repeat(40_042));
        let parsed =
            super::parse_lazy_markdown_range(&buffer, &mut rows, &mut lazy, 240_762..240_764)
                .expect("new tail must be parsed");
        assert_eq!(rows.len(), buffer.line_count());
        assert!(parsed.contains(&240_762));
        assert_eq!(rows[240_762].block_type, markdown::BlockType::Heading(1));
        assert_eq!(
            lazy.parsed_chunks.len(),
            buffer
                .line_count()
                .div_ceil(super::LARGE_MARKDOWN_CHUNK_LINES)
        );
    }

    #[test]
    fn lazy_markdown_repairs_shrink_even_when_chunk_count_is_unchanged() {
        let mut buffer =
            crate::buffer::Buffer::from_text("# Old\n\n```rust\nlet x = 1;\n```\n\n# Keep\n\n");
        let (mut rows, mut lazy) = super::new_lazy_markdown_decorations(buffer.line_count());
        super::parse_lazy_markdown_range(&buffer, &mut rows, &mut lazy, 0..buffer.line_count());
        buffer.replace(0..buffer.line_start(6), "# New\n\n");
        super::parse_lazy_markdown_range(&buffer, &mut rows, &mut lazy, 0..buffer.line_count());
        assert_eq!(rows, markdown::parse_decorations(buffer.text()));
        assert_eq!(lazy.fenced_code_spans, Some(Vec::new()));
    }

    #[test]
    fn lazy_markdown_repairs_chunk_identity_after_rows_were_resized_separately() {
        let mut buffer = crate::buffer::Buffer::from_text("# First\n\n");
        let (mut rows, mut lazy) = super::new_lazy_markdown_decorations(buffer.line_count());
        super::parse_lazy_markdown_range(&buffer, &mut rows, &mut lazy, 0..buffer.line_count());
        buffer.insert(buffer.len(), "# Added\n\n");
        rows.resize_with(buffer.line_count(), markdown::LineDecoration::default);
        assert!(lazy.is_parsed(0));
        super::parse_lazy_markdown_range(&buffer, &mut rows, &mut lazy, 2..3);
        assert_eq!(lazy.line_count, buffer.line_count());
        assert_eq!(rows[2].block_type, markdown::BlockType::Heading(1));
    }

    #[test]
    fn lazy_markdown_deleting_a_fence_rebuilds_the_cached_structure() {
        let mut lazy = super::LazyMarkdownDecorations::new(512);
        lazy.fenced_code_spans = Some(vec![10..40, 80..90]);
        lazy.resize_after_structural_edit(480, 10, 43, 11);
        assert_eq!(lazy.line_count, 480);
        assert!(lazy.fenced_code_spans.is_none());
        assert!(lazy.parsed_chunks.iter().all(|parsed| !parsed));
    }

    pub(super) fn test_line_display_info(
        row_heights: &[f32],
        extra_height: f32,
    ) -> super::LineDisplayInfo {
        let mut wrapped_line = gpui::WrappedLine::default();
        let layout: &mut std::sync::Arc<gpui::WrappedLineLayout> = &mut wrapped_line;
        std::sync::Arc::make_mut(layout).wrap_boundaries = (1..row_heights.len())
            .map(|glyph_ix| gpui::WrapBoundary {
                run_ix: 0,
                glyph_ix,
            })
            .collect();
        wrapped_line.set_row_heights(row_heights.iter().copied().map(gpui::px).collect());
        super::LineDisplayInfo {
            display_text: String::new(),
            display_to_buffer: Vec::new(),
            buffer_to_display: Vec::new(),
            base_runs: Vec::new(),
            font_size: 16.0,
            line_height: 24.0,
            visual_line_count: row_heights.len(),
            wrapped_line,
            wrap_width_px: None,
            unwrapped_width_px: 0.0,
            wrap_boundary_upstream_xs: Default::default(),
            extra_height,
            indent_px: 0.0,
            content_x: 0.0,
            horizontal_clip_right_x: None,
            selection_padding_left_px: 0.0,
        }
    }

    #[test]
    fn global_layout_invalidation_drops_stored_pane_caches_and_preserves_documents() {
        let mut panes = [super::pane::Pane::new(0), super::pane::Pane::new(1)];
        for (index, pane) in panes.iter_mut().enumerate() {
            pane.state.buffer = crate::buffer::Buffer::from_text("first\nsecond");
            pane.state.cursor.offset = index + 1;
            pane.state.scroll_offset = 24.0 * index as f32;
            pane.state.source_mode = index == 1;
            pane.state.line_display_info = vec![
                Some(Box::new(test_line_display_info(&[24.0], 0.0))),
                Some(Box::new(test_line_display_info(&[48.0], 0.0))),
            ];
            pane.state.invalidate_layout_cache();
        }

        for (index, pane) in panes.iter_mut().enumerate() {
            assert!(pane.state.line_display_info.is_empty());
            assert_eq!(pane.state.line_display_info.capacity(), 0);
            assert!(pane.state.layout_dirty);
            assert_eq!(pane.state.buffer.text(), "first\nsecond");
            assert_eq!(pane.state.cursor.offset, index + 1);
            assert_eq!(pane.state.scroll_offset, 24.0 * index as f32);
            assert_eq!(pane.state.source_mode, index == 1);
            // Restoration consumes the full geometry reset once; ordinary pane
            // swaps must then retain the newly shaped line cache.
            assert!(pane.state.take_layout_cache_invalidation());
            assert!(!pane.state.take_layout_cache_invalidation());
        }
    }

    #[test]
    fn global_layout_invalidation_releases_large_sparse_cache_without_refilling_it() {
        let mut state = super::PaneState::detached();
        state.line_display_info.resize(1_000_000, None);
        state.line_display_info[999_999] = Some(Box::new(test_line_display_info(&[24.0], 0.0)));
        state.invalidate_layout_cache();
        assert!(state.line_display_info.is_empty());
        assert_eq!(state.line_display_info.capacity(), 0);
        assert!(state.take_layout_cache_invalidation());

        state.line_display_info = vec![Some(Box::new(test_line_display_info(&[48.0], 0.0)))];
        state.invalidate_layout_cache();
        assert!(state.line_display_info.is_empty());
        assert!(state.take_layout_cache_invalidation());
        assert!(!state.take_layout_cache_invalidation());
    }

    #[test]
    fn line_display_info_totals_measured_row_heights_and_extra_height() {
        let mut info = test_line_display_info(&[24.0, 60.0, 24.0], 12.0);
        assert_eq!(info.text_height(), 108.0);
        assert_eq!(info.total_height(), 120.0);
        // The row count and base height stay unchanged, but the measured total changes.
        info.wrapped_line
            .set_row_heights(vec![gpui::px(60.0), gpui::px(40.0), gpui::px(24.0)]);
        assert_eq!(info.text_height(), 124.0);
        assert_eq!(info.total_height(), 136.0);
    }

    #[test]
    fn line_display_info_redistributed_row_heights_keep_totals_but_change_row_tops() {
        let mut info = test_line_display_info(&[60.0, 24.0, 24.0], 12.0);
        assert_eq!(info.text_height(), 108.0);
        assert_eq!(info.total_height(), 120.0);
        assert_eq!(info.wrapped_line.row_top(1, gpui::px(24.0)), gpui::px(60.0));
        assert_eq!(info.wrapped_line.row_top(2, gpui::px(24.0)), gpui::px(84.0));

        info.wrapped_line
            .set_row_heights(vec![gpui::px(24.0), gpui::px(60.0), gpui::px(24.0)]);
        assert_eq!(info.text_height(), 108.0);
        assert_eq!(info.total_height(), 120.0);
        assert_eq!(info.wrapped_line.row_top(1, gpui::px(24.0)), gpui::px(24.0));
        assert_eq!(info.wrapped_line.row_top(2, gpui::px(24.0)), gpui::px(84.0));
    }

    #[test]
    fn line_display_info_uses_uniform_fallback_without_row_metadata() {
        let mut info = test_line_display_info(&[24.0, 60.0, 24.0], 12.0);
        info.wrapped_line.set_row_heights(Vec::new());
        assert_eq!(info.text_height(), 72.0);
        assert_eq!(info.total_height(), 84.0);
    }

    #[test]
    fn line_display_info_hidden_text_does_not_contribute_height() {
        let mut info = test_line_display_info(&[60.0], 12.0);
        info.visual_line_count = 0;
        assert_eq!(info.text_height(), 0.0);
        assert_eq!(info.total_height(), 12.0);
    }

    #[test]
    fn table_task_click_targets_only_the_clicked_cell() {
        let row = "| - [ ] first | - [ ] second |";
        let cells = markdown::parse_table_cells_with_ranges(row);
        assert_eq!(cells.len(), 2);
        let (relative, replacement) = super::table_task_checkbox_edit_at(&cells[1].0, 0).unwrap();
        let absolute = cells[1].1.start + relative;
        assert_eq!(&row[absolute..absolute + 1], " ");
        let mut updated = row.to_string();
        updated.replace_range(absolute..absolute + 1, replacement);
        assert_eq!(updated, "| - [ ] first | - [x] second |");
    }

    #[test]
    fn table_task_click_targets_nested_item_after_break() {
        let cell = "- [ ] parent<br>  - [ ] child";
        let at = cell.find("child").unwrap();
        assert_eq!(
            &cell[super::table_cell_fragment_range(cell, at)],
            "  - [ ] child"
        );
        let (offset, replacement) = super::table_task_checkbox_edit_at(cell, at).unwrap();
        let mut updated = cell.to_string();
        updated.replace_range(offset..offset + 1, replacement);
        assert_eq!(updated, "- [ ] parent<br>  - [x] child");
    }

    #[test]
    fn table_task_click_requires_completed_marker_and_respects_protected_breaks() {
        for cell in ["- [ ]", "- [x]", "lead<br>- [ ]", "lead<br>- [x]"] {
            assert!(super::table_task_checkbox_edit_at(cell, cell.len()).is_none());
        }
        for cell in ["- [ ] ", "lead<br>- [ ] "] {
            let (offset, replacement) =
                super::table_task_checkbox_edit_at(cell, cell.len()).unwrap();
            assert_eq!(&cell[offset..offset + 1], " ");
            assert_eq!(replacement, "x");
        }
        for cell in ["`code<br>- [x] literal`", "[[note<br>- [x] literal]]"] {
            let at = cell.find("literal").unwrap();
            assert_eq!(super::table_cell_fragment_range(cell, at), 0..cell.len());
            assert!(super::table_task_checkbox_edit_at(cell, at).is_none());
        }
    }

    #[test]
    fn table_task_click_supports_ordered_and_uppercase_markers() {
        for (cell, expected) in [
            ("1. [X] first", "1. [ ] first"),
            ("2) [ ] todo<br>3) [x] done", "2) [ ] todo<br>3) [ ] done"),
            ("- [ ] first<br>1. [ ] 项目", "- [ ] first<br>1. [x] 项目"),
        ] {
            let (offset, replacement) =
                super::table_task_checkbox_edit_at(cell, cell.len()).unwrap();
            let mut updated = cell.to_string();
            updated.replace_range(offset..offset + 1, replacement);
            assert_eq!(updated, expected);
        }
    }

    #[test]
    fn syntax_reparse_keeps_unchanged_wrapped_paragraph_context() {
        let before = "a long paragraph that wraps over multiple visual rows\n\nsecond paragraph\n\n``\n\nafter\n";
        let previous = markdown::parse_decorations(before);
        let after = before.replacen("``", "```", 1);
        let current = markdown::parse_decorations_with_pending_fence(&after, 4);
        for line in [0, 1, 2, 6] {
            let old = super::stable_markdown_layout_context(&previous, line);
            assert!(old.is_some());
            assert_eq!(old, super::stable_markdown_layout_context(&current, line));
        }
    }

    #[test]
    fn syntax_reparse_invalidates_changed_references_and_neighbor_geometry() {
        let before = "[reference][target]\n\nplain text\n\n[target]: first.png\n";
        let after = before.replace("first.png", "second.png");
        let previous = markdown::parse_decorations(before);
        let current = markdown::parse_decorations(&after);
        assert_ne!(
            super::stable_markdown_layout_context(&previous, 0),
            super::stable_markdown_layout_context(&current, 0)
        );
        let previous = markdown::parse_decorations("plain\nneighbor\n");
        let current = markdown::parse_decorations("# heading\nneighbor\n");
        assert_ne!(
            super::stable_markdown_layout_context(&previous, 1),
            super::stable_markdown_layout_context(&current, 1)
        );
        let table = markdown::parse_decorations("| A | B |\n| --- | --- |\n| C | D |\n");
        assert!(super::stable_markdown_layout_context(&table, 0).is_none());
        let code = markdown::parse_decorations("```\ncode\n```\n");
        assert!(super::stable_markdown_layout_context(&code, 1).is_none());
    }

    #[test]
    fn syntax_reparse_reuses_context_after_line_insertion_without_reusing_edited_text() {
        let before = markdown::parse_decorations("start\n\nparagraph\n\nend\n");
        let after = markdown::parse_decorations("new\nstart\n\nparagraph\n\nend\n");
        let new_line = super::shift_line_after_transfer(2, 0, 1, 2);
        assert_eq!(new_line, 3);
        assert_eq!(
            super::stable_markdown_layout_context(&before, 2),
            super::stable_markdown_layout_context(&after, new_line)
        );
    }

    #[test]
    fn unchanged_previews_keep_measured_layout_across_nearby_edits() {
        for source in [
            "```mermaid\ngraph LR\n```\n\ntext\n",
            "$$\nx + y\n$$\n\ntext\n",
        ] {
            let old = markdown::parse_decorations(source);
            let edited_after = source.replace("text", "text!");
            let new = markdown::parse_decorations(&edited_after);
            let preview_line = old
                .iter()
                .position(|decoration| {
                    decoration
                        .block_preview
                        .as_ref()
                        .is_some_and(|p| p.is_anchor)
                })
                .unwrap();
            assert!(super::stable_preview_layout_context(
                &old[preview_line],
                &new[preview_line],
                preview_line,
                preview_line,
            ));
            let shifted = format!("intro\n{source}");
            let shifted_dec = markdown::parse_decorations(&shifted);
            assert!(super::stable_preview_layout_context(
                &old[preview_line],
                &shifted_dec[preview_line + 1],
                preview_line,
                preview_line + 1,
            ));
            let changed = source
                .replace("x + y", "x - y")
                .replace("graph LR", "graph TD");
            let changed_dec = markdown::parse_decorations(&changed);
            assert!(!super::stable_preview_layout_context(
                &old[preview_line],
                &changed_dec[preview_line],
                preview_line,
                preview_line,
            ));
        }
    }

    #[test]
    fn stable_layout_restore_ignores_candidate_at_new_line_count() {
        let mut layout = vec![None, None];
        super::restore_stable_layout_lines(&mut layout, [(1, "kept"), (2, "stale")]);
        assert_eq!(layout, vec![None, Some("kept")]);
    }

    #[test]
    fn undo_group_breaks_at_space_or_punctuation_not_each_letter() {
        assert!(!super::typing_starts_undo_group("a"));
        assert!(!super::typing_starts_undo_group("中"));
        assert!(super::typing_starts_undo_group(" "));
        assert!(super::typing_starts_undo_group("."));
    }

    use std::path::{Path, PathBuf};

    use super::{
        EditorView, LazyMarkdownDecorations, SparseLineGeometry, classify_file_kind_for_bytes,
        compute_incremental_markdown_decorations, edit_may_change_leading_indent,
        editor_can_start_content_edit, editor_is_read_only, generated_preview_content_in_range,
        generated_preview_intersects_range, heading_matches_anchor,
        line_display_transfer_line_bounds, markdown_plain_structural_edit_is_safe,
        markdown_syntax_expansion_allowed, markdown_table_cell_from_paste, markdown_table_from_tsv,
        new_lazy_markdown_decorations, normalize_ordered_list_numbers_in_buffer,
        normalize_pasted_newlines, ordered_list_near_line, parse_lazy_markdown_range,
        resolve_markdown_target_path, should_use_lazy_markdown_reparse, split_external_paths,
        split_markdown_target, text_tab_is_dirty, unique_import_path,
    };
    use crate::buffer::Buffer;
    use crate::markdown::{BlockType, parse_decorations};

    #[test]
    fn generated_preview_theme_refresh_keeps_tab_views_and_layout_images() {
        let mut cache = super::GeneratedPreviewTabCache::default();
        let key = "preview".to_string();
        let image = std::sync::Arc::new(gpui::RenderImage::new([image::Frame::new(
            image::RgbaImage::new(8, 4),
        )]));
        cache.keys.insert(key.clone());
        cache.images.insert(key.clone(), Some(image.clone()));
        cache
            .svgs
            .insert(key.clone(), std::sync::Arc::from("old svg"));
        cache.overlays.insert(key.clone(), (100, image.clone()));
        cache.views.insert(
            key.clone(),
            super::ImageViewState {
                zoom_factor: 2.5,
                pan_x: -30.0,
                pan_y: 44.0,
            },
        );
        cache.code_mode_preview_key = Some(key.clone());
        let mut retired = Vec::new();
        cache.invalidate_render_resources(&mut retired);
        assert!(cache.svgs.is_empty());
        assert!(cache.overlays.is_empty());
        assert_eq!(retired.len(), 1);
        assert!(std::sync::Arc::ptr_eq(
            cache.images[&key].as_ref().unwrap(),
            &image
        ));
        let view = cache.views[&key];
        assert_eq!(
            (view.zoom_factor, view.pan_x, view.pan_y),
            (2.5, -30.0, 44.0)
        );
        assert_eq!(cache.code_mode_preview_key, Some(key));
    }

    #[test]
    fn pasted_text_normalizes_all_newline_conventions() {
        assert_eq!(normalize_pasted_newlines("1\r2"), "1\n2");
        assert_eq!(normalize_pasted_newlines("1\r\n2"), "1\n2");
        assert_eq!(normalize_pasted_newlines("1\r2\n3\r\n4"), "1\n2\n3\n4");
        assert!(matches!(
            normalize_pasted_newlines("1\n2"),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    #[test]
    fn ordered_list_normalization_is_limited_to_the_deleted_line_neighborhood() {
        let decorations = parse_decorations("plain\nplain\nplain\n1. first\n3. second");

        assert!(!ordered_list_near_line(&decorations, 1));
        assert!(ordered_list_near_line(&decorations, 2));
        assert!(ordered_list_near_line(&decorations, 3));
    }

    #[test]
    fn generated_preview_refresh_is_limited_to_the_edited_range() {
        let decorations = parse_decorations("```mermaid\ngraph LR\n```\n\nplain text\n");

        assert!(generated_preview_content_in_range(&decorations, 0..3));
        assert!(!generated_preview_content_in_range(&decorations, 4..5));
    }

    #[test]
    fn rectangular_tsv_becomes_a_markdown_table() {
        assert_eq!(
            markdown_table_from_tsv("Name\tValue\nAlpha\t1\nBeta\t2\n").as_deref(),
            Some("| Name | Value |\n| --- | --- |\n| Alpha | 1 |\n| Beta | 2 |")
        );
        assert_eq!(
            markdown_table_from_tsv("A|B\tC\\D\n1\t2").as_deref(),
            Some("| A\\|B | C\\D |\n| --- | --- |\n| 1 | 2 |")
        );
    }

    #[test]
    fn ambiguous_tabbed_text_stays_plain() {
        assert_eq!(markdown_table_from_tsv("label\tvalue"), None);
        assert_eq!(markdown_table_from_tsv("A\tB\n1"), None);
        assert_eq!(markdown_table_from_tsv("one column\nsecond row"), None);
    }

    #[test]
    fn table_cell_paste_preserves_the_cell_boundary() {
        assert_eq!(
            markdown_table_cell_from_paste("first\nsecond|third\\four"),
            "first<br>second\\|third\\four"
        );
        assert_eq!(
            markdown_table_cell_from_paste(r"already\|escaped"),
            r"already\|escaped"
        );
        assert_eq!(markdown_table_cell_from_paste("A\tB\n1\t2"), "A\tB<br>1\t2");
    }

    #[test]
    fn cursor_blink_switches_only_between_opacity_endpoints() {
        assert_eq!(EditorView::next_cursor_blink_opacity(1.0, 0.0, 1.0), 0.0);
        assert_eq!(EditorView::next_cursor_blink_opacity(0.0, 0.0, 1.0), 1.0);
    }

    #[test]
    fn source_mode_preserves_every_markdown_source_byte_and_uses_identity_maps() {
        use super::FileKind;

        let source = "---\ntitle: 文🙂\ntags:\n  - one\n---\n# Heading **bold**\n> quote\n- [x] task\n| a | b |\n| --- | --- |\n| $x+y$ | first<br>second |\n![image](image.png) [link](note.md)\n```mermaid\ngraph TD\n  A --> B\n```\n$$\nx+y\n$$\n~~strike~~ ==mark== `code` <u>text</u>\ninline $x+y$ first<br>second &amp; :rocket: ^super^ ~sub~ [^note]\n[^note]: Footnote\n";
        let rendered = super::parse_decorations_for_file_kind(source, &FileKind::Markdown);
        let decorations =
            super::source_markdown_presentation(Vec::new(), &rendered, None, 0..rendered.len());
        let buffer = crate::buffer::Buffer::from_text(source);
        assert_eq!(decorations.len(), buffer.line_count());
        for (line, decoration) in decorations.iter().enumerate() {
            if matches!(
                rendered[line].block_type,
                BlockType::Heading(_)
                    | BlockType::UnorderedList
                    | BlockType::OrderedList
                    | BlockType::TaskList(_)
            ) {
                assert_eq!(decoration.block_type, rendered[line].block_type);
                assert_eq!(decoration.inline_spans, rendered[line].inline_spans);
                assert_eq!(decoration.syntax_ranges, rendered[line].syntax_ranges);
            }
            if matches!(
                rendered[line].block_type,
                BlockType::CodeBlock | BlockType::CodeBlockFence | BlockType::Table
            ) || rendered[line].block_preview.is_some()
            {
                assert_eq!(decoration.block_type, BlockType::Normal);
            }
            assert!(decoration.table_info.is_none());
            assert!(decoration.front_matter.is_none());
            assert!(decoration.block_preview.is_none());
            assert!(decoration.image_path.is_none());
            let text = buffer.line_content(line);
            let mut active_ranges = vec![1..1];
            super::helpers::expand_source_syntax(true, text.len(), &mut active_ranges);
            let (display, d2b, b2d, collapsed) = super::helpers::build_display_text(
                text,
                decoration,
                &active_ranges,
                false,
                None,
                0,
                0,
                0,
                0,
                0,
                1.0,
                1.0,
                1.0,
            );
            assert_eq!(display, text, "line {line}");
            assert_eq!(d2b, (0..text.len()).collect::<Vec<_>>());
            assert_eq!(b2d, (0..=text.len()).collect::<Vec<_>>());
            assert!(!collapsed);
            for offset in (0..=text.len()).filter(|offset| text.is_char_boundary(*offset)) {
                assert_eq!(
                    super::helpers::buffer_to_display_offset(&b2d, offset),
                    offset
                );
                if offset < text.len() {
                    assert_eq!(d2b[offset], offset);
                }
            }
        }

        assert!(
            rendered
                .iter()
                .any(|decoration| decoration.table_info.is_some())
        );
        assert!(
            rendered
                .iter()
                .any(|decoration| decoration.block_preview.is_some())
        );
        assert_eq!(buffer.text(), source);
        assert!(
            decorations
                .iter()
                .any(|row| row.block_type == BlockType::Heading(1))
        );
        assert!(decorations.iter().any(|row| !row.inline_spans.is_empty()));
    }

    #[test]
    fn source_markdown_incremental_projection_keeps_unaffected_styles_and_parser_context() {
        let before =
            "# Heading **bold**\n\ntext here\n\n```rust\n\n# not a heading\n\n```\n\n- [x] task\n";
        let after = before.replacen("text here", "text *here*\nnext", 1);
        let old = parse_decorations(before);
        let previous = super::source_markdown_presentation(Vec::new(), &old, None, 0..old.len());
        let heading_spans = previous[0].inline_spans.as_ptr();
        let old_buffer = Buffer::from_text(before);
        let start = before.find("text here").unwrap();
        let range = start..start + "text here".len();
        let inserted = "text *here*\nnext";
        let (start_line, old_end_line_exclusive, new_end_line_exclusive) =
            line_display_transfer_line_bounds(&old_buffer, &range, inserted);
        let buffer = Buffer::from_text(&after);
        let (canonical, parsed) = compute_incremental_markdown_decorations(
            old,
            &buffer,
            new_end_line_exclusive,
            old_end_line_exclusive,
            start_line,
            new_end_line_exclusive,
            after.len() as isize - before.len() as isize,
        )
        .expect("local edit uses incremental Markdown parsing");
        let transfer = super::PendingLineDisplayTransfer {
            cached_lines: Vec::new(),
            folded_anchor_offsets: Vec::new(),
            folded_image_anchor_offsets: Vec::new(),
            fit_width_image_anchor_offsets: Vec::new(),
            start_line,
            replaced_start_line: !range.is_empty()
                && range.start <= old_buffer.line_start(start_line)
                && range.end >= old_buffer.line_end(start_line),
            replaced_start_offset: range.start,
            replaced_end_offset: range.end,
            inserted_len: inserted.len(),
            fold_line_swap: None,
            old_end_line_exclusive,
            new_end_line_exclusive,
            dirty_start_line: parsed.start,
            dirty_end_line_exclusive: parsed.end,
            markdown_plain_decoration_transfer: false,
            force_full_markdown_reparse: false,
            byte_delta: after.len() as isize - before.len() as isize,
        };
        let presentation =
            super::source_markdown_presentation(previous, &canonical, Some(&transfer), parsed);
        let full = parse_decorations(&after);
        assert_eq!(canonical, full);
        assert_eq!(
            presentation,
            super::source_markdown_presentation(Vec::new(), &full, None, 0..full.len())
        );
        assert_eq!(presentation[0].inline_spans.as_ptr(), heading_spans);
        let code_line = (0..buffer.line_count())
            .find(|&line| buffer.line_content(line) == "# not a heading")
            .unwrap();
        assert_eq!(canonical[code_line].block_type, BlockType::CodeBlock);
        assert_eq!(presentation[code_line].block_type, BlockType::Normal);
        // The canonical cache must still reject a partial parse inside a fence,
        // even though the presentation rows have no code-block role.
        assert!(
            compute_incremental_markdown_decorations(
                canonical,
                &buffer,
                code_line + 1,
                code_line + 1,
                code_line,
                code_line + 1,
                0,
            )
            .is_err()
        );
    }

    #[test]
    fn source_markdown_lazy_projection_updates_only_parsed_rows() {
        let source = format!(
            "# Leading **heading**\n\n{}\n```mermaid\n{}\n```\n\n# Trailing *heading*\n",
            "plain\n\n".repeat(400),
            "# raw code\n\n".repeat(200)
        );
        let buffer = Buffer::from_text(&source);
        let (mut canonical, mut lazy) = new_lazy_markdown_decorations(buffer.line_count());
        let initial = parse_lazy_markdown_range(&buffer, &mut canonical, &mut lazy, 0..1).unwrap();
        let previous = super::source_markdown_presentation(Vec::new(), &canonical, None, initial);
        let spans = previous[0].inline_spans.as_ptr();
        let code_line = (0..buffer.line_count())
            .find(|&line| buffer.line_content(line) == "# raw code")
            .unwrap()
            + 150;
        let parsed =
            parse_lazy_markdown_range(&buffer, &mut canonical, &mut lazy, code_line..code_line + 1)
                .unwrap();
        assert!(parsed.start > 0);
        let presentation = super::source_markdown_presentation(previous, &canonical, None, parsed);
        assert_eq!(presentation[0].inline_spans.as_ptr(), spans);
        assert_eq!(canonical[code_line].block_type, BlockType::CodeBlock);
        assert_eq!(presentation[code_line].block_type, BlockType::Normal);
        assert!(presentation[code_line].block_preview.is_none());
        assert!(
            parse_lazy_markdown_range(&buffer, &mut canonical, &mut lazy, code_line..code_line + 1)
                .is_none()
        );
        assert_eq!(
            presentation,
            super::source_markdown_presentation(Vec::new(), &canonical, None, 0..canonical.len())
        );
    }

    #[test]
    fn reading_mode_is_editable_and_keeps_markdown_syntax_folded() {
        assert!(!editor_is_read_only(false, true));
        assert!(!markdown_syntax_expansion_allowed(false, true));

        assert!(editor_is_read_only(true, false));
        assert!(!markdown_syntax_expansion_allowed(true, false));

        assert!(!editor_is_read_only(false, false));
        assert!(markdown_syntax_expansion_allowed(false, false));

        assert!(editor_can_start_content_edit(false, true));
        assert!(!editor_can_start_content_edit(true, true));
        assert!(!editor_can_start_content_edit(false, false));
    }

    #[test]
    fn fs_rename_events_preserve_old_and_new_paths() {
        use notify::EventKind;
        use notify::event::{ModifyKind, RenameMode};

        let both = notify::Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
            .add_path("/workspace/old.md".into())
            .add_path("/workspace/new.md".into());
        assert_eq!(
            EditorView::fs_rename_mappings(&[both]),
            vec![("/workspace/old.md".into(), "/workspace/new.md".into())]
        );

        let from = notify::Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::From)))
            .add_path("/workspace/old-dir".into())
            .set_tracker(7);
        let to = notify::Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::To)))
            .add_path("/workspace/new-dir".into())
            .set_tracker(7);
        assert_eq!(
            EditorView::fs_rename_mappings(&[from, to]),
            vec![("/workspace/old-dir".into(), "/workspace/new-dir".into())]
        );
    }

    #[test]
    fn file_structure_events_force_sidebar_refresh() {
        use notify::EventKind;
        use notify::event::{CreateKind, DataChange, ModifyKind, RemoveKind, RenameMode};

        for event in [
            notify::Event::new(EventKind::Create(CreateKind::File)),
            notify::Event::new(EventKind::Remove(RemoveKind::File)),
            notify::Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both))),
            notify::Event::new(EventKind::Any),
        ] {
            assert!(EditorView::fs_events_require_structure_refresh(&[event]));
        }

        let content_write =
            notify::Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)));
        assert!(!EditorView::fs_events_require_structure_refresh(&[
            content_write,
        ]));
    }

    #[test]
    fn syntax_aliases_do_not_turn_binary_files_into_code() {
        assert_eq!(
            classify_file_kind_for_bytes(Path::new("module.wasm"), b"\0asm\x01\0\0\0"),
            super::FileKind::Binary
        );
        assert_eq!(
            classify_file_kind_for_bytes(Path::new("module.wat"), b"(module)"),
            super::FileKind::Code {
                language: "WebAssembly".into()
            }
        );
        assert_eq!(
            classify_file_kind_for_bytes(Path::new("schema.fbs"), b"table User {}"),
            super::FileKind::Code {
                language: "FlatBuffers".into()
            }
        );
    }

    #[test]
    fn markdown_extensions_include_mdx() {
        for path in ["note.md", "note.markdown", "note.mdx", "NOTE.MDX"] {
            assert_eq!(
                classify_file_kind_for_bytes(Path::new(path), b"# document"),
                super::FileKind::Markdown,
                "{path}",
            );
        }
    }

    #[test]
    fn external_drop_splits_markdown_files_from_attachments() {
        let paths = [
            "note.md",
            "guide.MARKDOWN",
            "page.mdx",
            "image.png",
            "data.pdf",
        ]
        .map(PathBuf::from);
        let (markdown, attachments) = split_external_paths(&paths);
        assert_eq!(
            markdown,
            ["note.md", "guide.MARKDOWN", "page.mdx"].map(PathBuf::from)
        );
        assert_eq!(attachments, ["image.png", "data.pdf"].map(PathBuf::from));
    }

    #[test]
    fn generated_previews_render_only_when_they_intersect_the_viewport() {
        assert!(generated_preview_intersects_range(10, 14, 12, 20));
        assert!(generated_preview_intersects_range(12, 20, 10, 14));
        assert!(generated_preview_intersects_range(10, 20, 10, 20));
        assert!(!generated_preview_intersects_range(1, 9, 10, 20));
        assert!(!generated_preview_intersects_range(21, 30, 10, 20));
    }

    #[test]
    fn indent_guide_step_cache_only_invalidates_for_leading_whitespace_edits() {
        let buffer = Buffer::from_text("fn main() {\n    println!(\"ok\");\n}\n");
        let body_offset = buffer.line_start(1) + 8;
        assert!(!edit_may_change_leading_indent(
            &buffer,
            &(body_offset..body_offset + 1),
            "x",
        ));

        let indent_end = buffer.line_start(1) + 4;
        assert!(edit_may_change_leading_indent(
            &buffer,
            &(buffer.line_start(1)..indent_end),
            "  ",
        ));
        assert!(edit_may_change_leading_indent(
            &buffer,
            &(indent_end..indent_end),
            "\t",
        ));
        assert!(edit_may_change_leading_indent(
            &buffer,
            &(body_offset..body_offset),
            "\n",
        ));
        assert!(edit_may_change_leading_indent(
            &buffer,
            &(buffer.line_end(0)..buffer.line_start(2)),
            "",
        ));
    }

    #[test]
    fn local_history_transaction_records_multiple_buffer_edits() {
        let mut buffer = Buffer::from_text("alpha\nbeta\n");
        buffer.begin_edit_recording();
        buffer.insert(0, "X");
        buffer.replace(7..11, "B");
        let edits = buffer.finish_edit_recording();

        let before = super::EditorSnapshot {
            text: "alpha\nbeta\n".to_string(),
            cursor_offset: 0,
            cursor_anchor: 0,
            scroll_offset: 0.0,
            extra_cursors: Vec::new(),
        };
        let after = super::EditorSnapshot {
            text: buffer.text().to_string(),
            cursor_offset: buffer.len(),
            cursor_anchor: buffer.len(),
            scroll_offset: 10.0,
            extra_cursors: Vec::new(),
        };
        let mut history = super::history_store::TabHistory::default();
        history.push_undo_transaction(
            edits,
            super::history_store::SnapshotViewState::from(&before),
            super::history_store::SnapshotViewState::from(&after),
            false,
        );
        assert_eq!(history.take_undo(&after), Some(before.clone()));
        assert_eq!(history.take_redo(&before), Some(after));
    }

    #[test]
    fn vertical_navigation_keeps_front_matter_delimiters_but_skips_table_separators() {
        for source in [
            "---\nenabled: true\n---\nBody",
            "---\nenabled: true\n...\nBody",
            "-\nenabled: true\n-\nBody",
            "| Key | Value |\n| --- | --- |\n| flag | true |",
        ] {
            let buffer = Buffer::from_text(source);
            let decorations = parse_decorations(source);
            let table = decorations[0].table_info.as_ref().unwrap();
            let separator_line = if table.is_front_matter { 2 } else { 1 };
            for downward in [true, false] {
                let start_line = if downward {
                    separator_line - 1
                } else {
                    separator_line + 1
                };
                let mut cursor = crate::cursor::Cursor::new();
                cursor.move_to(buffer.line_start(start_line) + 1, &buffer);
                if downward {
                    cursor.move_down(&buffer);
                } else {
                    cursor.move_up(&buffer);
                }
                assert_eq!(buffer.offset_to_line_col(cursor.offset).0, separator_line);
                let landed = cursor;
                if let Some(offset) = super::table_separator_skip_offset(
                    &buffer,
                    &decorations,
                    cursor.offset,
                    downward,
                ) {
                    cursor.move_to(offset, &buffer);
                }
                if table.is_front_matter {
                    assert_eq!(cursor, landed, "delimiter stays focusable: {source}");
                } else {
                    let expected_line = if downward { 2 } else { 0 };
                    assert_eq!(buffer.offset_to_line_col(cursor.offset), (expected_line, 1));
                }
            }
        }
    }

    #[test]
    fn front_matter_boolean_toggle_preserves_source_positions_and_history() {
        for (token, toggled) in [
            ("true", "false"),
            ("True", "False"),
            ("TRUE", "FALSE"),
            ("false", "true"),
            ("False", "True"),
            ("FALSE", "TRUE"),
        ] {
            let source = format!("---\nconfig:\n  完了: {token}   # keep [ ]\n---\n\nbody🙂\n");
            let expected = source.replacen(token, toggled, 1);
            let mut buffer = Buffer::from_text(&source);
            let decorations = parse_decorations(&source);
            let (range, replacement) =
                super::front_matter_boolean_edit(&buffer, &decorations[2], 2).unwrap();
            assert_eq!(&source[range.clone()], token);
            let mut cursor = crate::cursor::Cursor {
                offset: source.find("body").unwrap(),
                anchor: 0,
            };
            let mut extra = vec![crate::cursor::Cursor {
                offset: source.len(),
                anchor: range.start,
            }];
            let before = super::EditorSnapshot {
                text: source.clone(),
                cursor_offset: cursor.offset,
                cursor_anchor: cursor.anchor,
                scroll_offset: 25.0,
                extra_cursors: vec![(extra[0].offset, extra[0].anchor)],
            };
            let mut marked = Some(range.end..source.len());
            let mut extra_marked = vec![0..range.start, range.clone()];
            let mut affinity = Some(super::WrapBoundaryAffinity {
                offset: cursor.offset,
                kind: super::WrapBoundaryAffinityKind::Upstream,
            });
            buffer.begin_edit_recording();
            buffer.replace(range.clone(), replacement);
            super::remap_source_edit_positions(
                &mut cursor,
                &mut extra,
                &mut marked,
                &mut extra_marked,
                &mut affinity,
                &range,
                replacement.len(),
            );
            let edits = buffer.finish_edit_recording();
            let new_end = range.start + replacement.len();
            assert_eq!(buffer.text(), expected);
            assert_eq!(edits.len(), 1);
            assert_eq!(edits[0].start, range.start);
            assert_eq!(edits[0].deleted_text, token);
            assert_eq!(edits[0].inserted_text, toggled);
            assert_eq!(cursor.offset, expected.find("body").unwrap());
            assert_eq!(cursor.anchor, 0);
            assert_eq!(
                (extra[0].offset, extra[0].anchor),
                (expected.len(), range.start)
            );
            assert_eq!(marked, Some(new_end..expected.len()));
            assert_eq!(extra_marked, vec![0..range.start, range.start..new_end]);
            assert_eq!(affinity.unwrap().offset, cursor.offset);
            assert_eq!(
                affinity.unwrap().kind,
                super::WrapBoundaryAffinityKind::Upstream
            );
            let after = super::EditorSnapshot {
                text: expected.clone(),
                cursor_offset: cursor.offset,
                cursor_anchor: cursor.anchor,
                scroll_offset: before.scroll_offset,
                extra_cursors: vec![(extra[0].offset, extra[0].anchor)],
            };
            let mut history = super::history_store::TabHistory::default();
            history.push_undo_transaction(
                edits.clone(),
                super::history_store::SnapshotViewState::from(&before),
                super::history_store::SnapshotViewState::from(&after),
                false,
            );
            assert_eq!(history.take_undo(&after), Some(before.clone()));
            assert_eq!(history.take_redo(&before), Some(after));
            assert!(buffer.apply_edits_inverse(&edits));
            assert_eq!(buffer.text(), source);
            assert!(buffer.apply_edits_forward(&edits));
            assert_eq!(buffer.text(), expected);
            // Repeated clicks toggle the token again without relocating the caret.
            let updated = parse_decorations(buffer.text());
            let (range, replacement) =
                super::front_matter_boolean_edit(&buffer, &updated[2], 2).unwrap();
            buffer.replace(range.clone(), replacement);
            super::remap_source_edit_positions(
                &mut cursor,
                &mut extra,
                &mut marked,
                &mut extra_marked,
                &mut affinity,
                &range,
                replacement.len(),
            );
            assert_eq!(buffer.text(), source);
            assert_eq!(cursor.offset, before.cursor_offset);
            assert_eq!(cursor.anchor, before.cursor_anchor);
        }
    }

    #[test]
    fn front_matter_boolean_offsets_clamp_inside_token_and_shift_suffix() {
        for (old_len, new_len) in [(4, 5), (5, 4)] {
            let range = 10..10 + old_len;
            for offset in 0..=25 {
                let expected = if offset <= 10 {
                    offset
                } else if offset >= range.end {
                    offset - old_len + new_len
                } else {
                    10 + (offset - 10).min(new_len)
                };
                assert_eq!(
                    super::offset_after_source_replacement(offset, &range, new_len),
                    expected
                );
            }
        }
        let mut cursor = crate::cursor::Cursor {
            offset: 14,
            anchor: 15,
        };
        let mut marked = Some(14..15);
        let mut affinity = Some(super::WrapBoundaryAffinity {
            offset: 15,
            kind: super::WrapBoundaryAffinityKind::Downstream,
        });
        super::remap_source_edit_positions(
            &mut cursor,
            &mut [],
            &mut marked,
            &mut [],
            &mut affinity,
            &(10..15),
            4,
        );
        assert_eq!((cursor.offset, cursor.anchor), (14, 14));
        assert_eq!(marked, Some(14..14));
        assert_eq!(affinity.unwrap().offset, 14);
    }

    #[test]
    fn front_matter_boolean_edit_rejects_quoted_and_non_boolean_values() {
        let source = "---\nquoted: 'true'\nempty: null\ntext: '[ ]'\ndescription: |\n  true\n---\n";
        let buffer = Buffer::from_text(source);
        let decorations = parse_decorations(source);
        for line in 0..buffer.line_count() {
            assert!(super::front_matter_boolean_edit(&buffer, &decorations[line], line).is_none());
        }
    }

    #[test]
    fn front_matter_sparse_fold_geometry_skips_entire_block_before_hidden_rows_are_shaped() {
        let source = format!(
            "---\nbody: |-\n{}---\nBody\n{}",
            "  scalar row\n".repeat(1200),
            "paragraph\n".repeat(3000)
        );
        let buffer = Buffer::from_text(&source);
        let decorations = parse_decorations(&source);
        let range = super::fold::front_matter_fold_range(&decorations, 0).unwrap();
        let mut geometry = SparseLineGeometry::default();
        geometry.reset(buffer.line_count(), 20.0);
        // Opener, summary row, and closer keep measured height; interior YAML collapses.
        let hidden = super::fold::front_matter_fold_hidden_rows(&range);
        for line in hidden.clone() {
            geometry.set_measured_height(line, 0.0);
        }
        assert_eq!(geometry.y_offset(range.end, 8.0), 68.0);
        assert_eq!(geometry.line_at_y(27.9, 8.0), 0);
        assert_eq!(geometry.line_at_y(28.0, 8.0), 1);
        assert_eq!(geometry.line_at_y(48.0, 8.0), range.end - 1);
        geometry.clear_range_preserving_fold(0..range.end, Some(hidden));
        assert_eq!(geometry.y_offset(range.end, 8.0), 68.0);
        assert_eq!(geometry.line_at_y(48.0, 8.0), range.end - 1);
        geometry.clear_range_preserving_fold(range.clone(), None);
        assert_eq!(
            geometry.y_offset(range.end, 8.0),
            8.0 + range.end as f64 * 20.0
        );
        assert_eq!(buffer.text(), source);
    }

    #[test]
    fn sparse_line_geometry_roundtrips_measured_heights_across_blocks() {
        let mut geometry = SparseLineGeometry::default();
        geometry.reset(2_000_001, 20.0);
        geometry.set_measured_height(10, 40.0);
        geometry.set_measured_height(300, 10.0);
        geometry.set_measured_height(1_999_999, 60.0);

        assert_eq!(geometry.y_offset(10, 8.0), 208.0);
        assert_eq!(geometry.y_offset(11, 8.0), 248.0);
        assert_eq!(geometry.y_offset(301, 8.0), 6_038.0);
        assert_eq!(geometry.line_at_y(6_037.9, 8.0), 300);
        assert_eq!(geometry.line_at_y(6_038.0, 8.0), 301);

        let last_line_y = geometry.y_offset(1_999_999, 8.0);
        assert_eq!(geometry.line_at_y(last_line_y, 8.0), 1_999_999);
        assert_eq!(geometry.line_at_y(last_line_y + 59.9, 8.0), 1_999_999);

        geometry.clear_range(300..301);
        assert_eq!(geometry.y_offset(301, 8.0), 6_048.0);
    }

    #[test]
    fn sparse_line_geometry_splices_measured_heights_around_structural_edits() {
        let mut geometry = SparseLineGeometry::default();
        geometry.reset(8, 20.0);
        geometry.set_measured_height(1, 30.0);
        geometry.set_measured_height(3, 40.0);
        geometry.set_measured_height(6, 50.0);

        geometry.splice_lines(3, 4, 5, 9, 20.0);

        assert_eq!(geometry.measured_deltas.get(&1), Some(&10.0));
        assert!(!geometry.measured_deltas.contains_key(&3));
        assert_eq!(geometry.measured_deltas.get(&7), Some(&30.0));
        assert_eq!(geometry.y_offset(8, 0.0), 200.0);

        geometry.splice_lines(3, 5, 4, 8, 20.0);
        assert_eq!(geometry.measured_deltas.get(&1), Some(&10.0));
        assert_eq!(geometry.measured_deltas.get(&6), Some(&30.0));
        assert_eq!(geometry.y_offset(7, 0.0), 180.0);

        let mut uninitialized = SparseLineGeometry::default();
        uninitialized.splice_lines(0, 1, 2, 9, 20.0);
        assert_eq!(uninitialized.line_count, 9);
        assert_eq!(uninitialized.default_height, 20.0);
        assert!(uninitialized.measured_deltas.is_empty());
    }

    #[test]
    fn long_document_splices_keep_measured_context_and_fold_heights_stable() {
        let mut geometry = SparseLineGeometry::default();
        geometry.reset(2_000_000, 24.0);
        geometry.set_measured_height(999_995, 144.0);
        geometry.set_measured_height(999_996, 0.0);
        geometry.set_measured_height(1_000_004, 72.0);
        let cursor_top = geometry.y_offset(1_000_000, 8.0);
        let suffix_top = geometry.y_offset(1_000_005, 8.0);
        geometry.splice_lines(1_000_000, 1_000_001, 1_000_002, 2_000_001, 24.0);
        assert_eq!(geometry.y_offset(1_000_000, 8.0), cursor_top);
        assert_eq!(geometry.y_offset(1_000_006, 8.0), suffix_top + 24.0);
        assert_eq!(geometry.measured_deltas[&999_996], -24.0);
        geometry.splice_lines(1_000_000, 1_000_002, 1_000_001, 2_000_000, 24.0);
        assert_eq!(geometry.y_offset(1_000_000, 8.0), cursor_top);
        assert_eq!(geometry.y_offset(1_000_005, 8.0), suffix_top);
    }

    /// Drives `compute_incremental_markdown_decorations` for an `old -> new`
    /// edit derived from the byte-level diff of the two texts, then asserts the
    /// incremental result is byte-for-byte identical (via `Debug`) to a full
    /// `parse_decorations` of the new text. Returns `true` when the incremental
    /// path was taken (it may legitimately bail, in which case the test only
    /// checks that the caller would fall back to a full parse).
    fn assert_incremental_matches_full(old_text: &str, new_text: &str) -> bool {
        let prefix = old_text
            .bytes()
            .zip(new_text.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let max_suffix = old_text.len().min(new_text.len()) - prefix;
        let suffix = old_text
            .bytes()
            .rev()
            .zip(new_text.bytes().rev())
            .take_while(|(a, b)| a == b)
            .take(max_suffix)
            .count();

        let replaced_range = prefix..(old_text.len() - suffix);
        let inserted_text = &new_text[prefix..(new_text.len() - suffix)];

        let old_buffer = Buffer::from_text(old_text);
        let (start_line, old_end_line_exclusive, new_end_line_exclusive) =
            line_display_transfer_line_bounds(&old_buffer, &replaced_range, inserted_text);

        let new_buffer = Buffer::from_text(new_text);
        let old_decorations = parse_decorations(old_text);
        let byte_delta = new_text.len() as isize - old_text.len() as isize;

        let incremental = compute_incremental_markdown_decorations(
            old_decorations,
            &new_buffer,
            new_end_line_exclusive,
            old_end_line_exclusive,
            start_line,
            new_end_line_exclusive,
            byte_delta,
        );

        match incremental {
            Ok((result, _)) => {
                let full = parse_decorations(new_text);
                assert_eq!(
                    format!("{result:#?}"),
                    format!("{full:#?}"),
                    "incremental decorations diverged from full parse for edit\nOLD:\n{old_text}\nNEW:\n{new_text}"
                );
                true
            }
            Err(_) => false,
        }
    }

    #[test]
    fn incremental_markdown_matches_full_for_inline_edit() {
        assert!(assert_incremental_matches_full(
            "# Title\n\npara one\npara two\n\nmore\n",
            "# Title\n\npara **one**\npara two\n\nmore\n",
        ));
    }

    #[test]
    fn incremental_list_recovery_matches_full_parse_when_typing_or_removing_empty_items() {
        for (old, new) in [
            (
                "intro\n\n- abc\n- [x] abc\n-\n\noutro\n",
                "intro\n\n- abc\n- [x] abc\n- \n\noutro\n",
            ),
            (
                "intro\n\n1. [ ] abc\n2.\n\noutro\n",
                "intro\n\n1. [ ] abc\n2. \n\noutro\n",
            ),
            (
                "intro\n\n> - [X] abc\n> - \n\noutro\n",
                "intro\n\n> - [X] abc\n> -\n\noutro\n",
            ),
        ] {
            assert!(
                assert_incremental_matches_full(old, new),
                "{old:?} -> {new:?}"
            );
            assert!(
                assert_incremental_matches_full(new, old),
                "{new:?} -> {old:?}"
            );
        }
    }

    #[test]
    fn lazy_list_recovery_matches_full_parse_across_chunk_boundaries() {
        let padding = "paragraph\n\n".repeat(super::LARGE_MARKDOWN_CHUNK_LINES / 2 - 1);
        let source = format!("{padding}- abc\n- [x] **done**\n- \n\n1. [ ] task\n2. \n\noutro\n");
        let buffer = Buffer::from_text(&source);
        let full = parse_decorations(&source);
        let (mut lazy_rows, mut lazy) = super::new_lazy_markdown_decorations(buffer.line_count());
        for line in (0..buffer.line_count()).rev() {
            if matches!(buffer.line_content(line), "- [x] **done**" | "1. [ ] task") {
                super::parse_lazy_markdown_range(
                    &buffer,
                    &mut lazy_rows,
                    &mut lazy,
                    line..line + 1,
                );
                assert_eq!(lazy_rows[line], full[line], "line {line}");
                assert_eq!(lazy_rows[line + 1], full[line + 1], "line {}", line + 1);
                assert!(matches!(lazy_rows[line].block_type, BlockType::TaskList(_)));
            }
        }
    }

    #[test]
    fn task_checkbox_edits_target_the_marker_not_checkbox_text_in_content() {
        for (source, expected) in [
            ("- [x] item [ ]", "- [ ] item [ ]"),
            ("- [X] item", "- [ ] item"),
            ("  * [ ] item [x]", "  * [x] item [x]"),
            ("1. [x] item", "1. [ ] item"),
            ("> 12) [ ] 项目", "> 12) [x] 项目"),
            ("-\t[X]\titem", "-\t[ ]\titem"),
        ] {
            let (range, replacement) = super::task_checkbox_edit(source).unwrap();
            let mut result = source.to_string();
            result.replace_range(range, replacement);
            assert_eq!(result, expected, "{source:?}");
        }
        for source in ["text [ ]", "1.[x] text", "- [x]not a task"] {
            assert!(super::task_checkbox_edit(source).is_none());
        }
        assert_eq!(super::EditorView::detect_block_prefix_len("1. [x] done"), 7);
        assert_eq!(super::EditorView::detect_block_prefix_len("* [X] done"), 6);
        for (source, expected) in [
            ("- [x] item", "- [ ] "),
            ("*\t[X]\titem", "*\t[ ] "),
            ("9. [ ] item", "10. [ ] "),
            ("9)\t[x] item", "10)\t[ ] "),
        ] {
            assert_eq!(super::task_list_continuation(source).unwrap().0, expected);
        }
    }

    #[test]
    fn incremental_markdown_refreshes_strikethrough_when_delimiter_closes() {
        assert!(assert_incremental_matches_full(
            "before\n\n~~1~\n\nafter\n",
            "before\n\n~~1~~\n\nafter\n",
        ));
    }

    #[test]
    fn incremental_markdown_keeps_adjacent_invalid_strikethrough_lines_isolated() {
        assert!(assert_incremental_matches_full(
            "before\n\n~~1 ~~\n~~ 1~\n\nafter\n",
            "before\n\n~~1 ~~\n~~ 1~~\n\nafter\n",
        ));
    }

    #[test]
    fn markdown_plain_transfer_rejects_edits_on_lines_with_inline_delimiters() {
        assert!(
            super::markdown_plain_edit_can_change_inline_delimiter_flanking(" ", "**生态改进：**")
        );
        assert!(super::markdown_plain_edit_can_change_inline_delimiter_flanking("内容", "~~~~"));
        assert!(super::markdown_plain_edit_can_change_inline_delimiter_flanking("text", "**"));
        assert!(super::markdown_plain_edit_can_change_inline_delimiter_flanking(" ", "*重点：*"));
        assert!(super::markdown_plain_edit_can_change_inline_delimiter_flanking(" ", "~~删除：~~"));
        assert!(super::markdown_plain_edit_can_change_inline_delimiter_flanking(" ", "#title"));
        assert!(super::markdown_plain_edit_can_change_inline_delimiter_flanking("x", ">quote"));
        assert!(super::markdown_plain_edit_can_change_inline_delimiter_flanking("x", "a|b"));
        assert!(
            super::markdown_plain_edit_can_change_inline_delimiter_flanking(
                "高",
                "**生态改进：** "
            )
        );
        assert!(!super::markdown_plain_edit_can_change_inline_delimiter_flanking(" ", "普通文本"));
    }

    #[test]
    fn incremental_markdown_matches_full_for_heading_edit() {
        assert!(assert_incremental_matches_full(
            "intro\n\n## Section\n\nbody text here\n\noutro\n",
            "intro\n\n### Section\n\nbody text here\n\noutro\n",
        ));
    }

    #[test]
    fn discontinuous_ordered_markers_remain_indentable_without_reclassifying_code() {
        let source = "intro\n3. three\n9. nine";
        let rows = parse_decorations(source);
        for line in 1..3 {
            assert_eq!(
                super::list_indent_width_for_source(&rows[line], source.lines().nth(line).unwrap()),
                Some(3)
            );
        }
        let source = "```text\n3. literal\n```";
        let rows = parse_decorations(source);
        assert_eq!(
            super::list_indent_width_for_source(&rows[1], "3. literal"),
            None
        );
    }

    #[test]
    fn incremental_markdown_tracks_neighboring_block_changes() {
        let mut incremental_cases = 0;
        for newline in ["\n", "\r\n"] {
            for (before, after) in [
                (
                    "> | A | B |\n> | --- | --- |\n> | one | two |",
                    "> | A | B |\n> | --- | --- |\n| one | two |",
                ),
                (
                    "| A | B |\n| --- | --- |\n| one | two |",
                    "| A | B |\n| --- | --- |\n> | one | two |",
                ),
                (
                    "```text\nplain\n```\n\n~~~~\ncode\n~~~~",
                    "```text\n~~~~\n```\n\n~~~~\ncode\n~~~~",
                ),
                ("cate\n---", "cate\n\n---"),
                ("cate\n---", "---\ncate\n---"),
                ("---\ncate\n---", "---\n\ncate\n---"),
                ("#plain\nsecond\n--", "#plain\nsecond\n---"),
                ("- first\n  second\n  ==", "- first\n  second\n  ==="),
                ("> [!NOTE]\n> body", "> [!NOTE] title\n> body"),
                (
                    "<div>\n| A | B |\n| -- | -- |\n</div>",
                    "<div>\n| A | B |\n| --- | --- |\n</div>",
                ),
                ("> first\n> second\n> ==", "> first\n> second\n> ==="),
                (
                    "```text\n- literal\n  x\n```",
                    "```text\n- literal\n  - \n```",
                ),
                (
                    "<pre>\n- literal\n  x\n</pre>",
                    "<pre>\n- literal\n  - \n</pre>",
                ),
            ] {
                let before = format!("intro\n\n{before}\n\noutro\n").replace('\n', newline);
                let after = format!("intro\n\n{after}\n\noutro\n").replace('\n', newline);
                incremental_cases += usize::from(assert_incremental_matches_full(&before, &after));
                incremental_cases += usize::from(assert_incremental_matches_full(&after, &before));
            }
        }
        assert!(incremental_cases > 0);
    }

    #[test]
    fn incremental_markdown_matches_full_for_newline_insertion() {
        assert!(assert_incremental_matches_full(
            "alpha\n\nfirst line\n\nbeta\n\ngamma\n",
            "alpha\n\nfirst\nline\n\nbeta\n\ngamma\n",
        ));
    }

    #[test]
    fn incremental_markdown_matches_full_for_line_deletion() {
        assert!(assert_incremental_matches_full(
            "alpha\n\none\ntwo\nthree\n\nbeta\n",
            "alpha\n\none\nthree\n\nbeta\n",
        ));
    }

    #[test]
    fn incremental_markdown_matches_full_for_list_edit() {
        assert!(assert_incremental_matches_full(
            "intro\n\n- one\n- two\n- three\n\nend\n",
            "intro\n\n- one\n- two two\n- three\n\nend\n",
        ));
    }

    #[test]
    fn incremental_markdown_matches_full_when_third_level_list_space_is_typed() {
        assert!(assert_incremental_matches_full(
            "- A\n  - B\n    -\n",
            "- A\n  - B\n    - \n",
        ));
    }

    #[test]
    fn global_markdown_edits_bypass_lazy_chunk_parsing() {
        assert!(should_use_lazy_markdown_reparse(
            super::LARGE_MARKDOWN_MIN_LINES,
            false,
        ));
        assert!(!should_use_lazy_markdown_reparse(
            super::LARGE_MARKDOWN_MIN_LINES,
            true,
        ));
    }

    #[test]
    fn lazy_markdown_keeps_context_for_long_fenced_code_blocks() {
        let mut lines = vec!["```markdown".to_string()];
        for line in 1..2_301 {
            lines.push(match line {
                767 => String::new(),
                800 => "# not a heading".to_string(),
                _ => "plain code".to_string(),
            });
        }
        lines.push("```".to_string());
        let buffer = Buffer::from_text(&lines.join("\n"));
        let (mut decorations, mut lazy) = new_lazy_markdown_decorations(buffer.line_count());

        let parsed_range =
            parse_lazy_markdown_range(&buffer, &mut decorations, &mut lazy, 800..801)
                .expect("lazy range parsed");
        assert!(parsed_range.contains(&800));
        assert_eq!(decorations[800].block_type, BlockType::CodeBlock);
    }

    #[test]
    fn lazy_markdown_keeps_rule_delimited_text_plain_across_chunks() {
        for newline in ["\n", "\r\n"] {
            for start in [
                super::LARGE_MARKDOWN_CHUNK_LINES - 1,
                super::LARGE_MARKDOWN_CHUNK_LINES,
            ] {
                let mut lines = vec![""; start];
                lines.extend(["---", "cate", "---", "", "after"]);
                let source = lines.join(newline);
                let buffer = Buffer::from_text(&source);
                let full = parse_decorations(&source);
                let (mut decorations, mut lazy) =
                    new_lazy_markdown_decorations(buffer.line_count());
                parse_lazy_markdown_range(
                    &buffer,
                    &mut decorations,
                    &mut lazy,
                    start + 1..start + 2,
                )
                .expect("rule-delimited paragraph parsed");
                assert_eq!(decorations[start + 1].block_type, BlockType::Normal);
                for line in start..start + 3 {
                    assert_eq!(decorations[line], full[line], "line {line}");
                }
            }
        }
    }

    #[test]
    fn lazy_markdown_keeps_context_for_long_multiline_emphasis() {
        let mut lines = vec!["*opening".to_string()];
        lines.extend((0..700).map(|line| format!("middle {line}")));
        lines.extend(["closing*".to_string(), String::new(), "after".to_string()]);
        let source = lines.join("\n");
        let buffer = Buffer::from_text(&source);
        let full = parse_decorations(&source);
        let (mut decorations, mut lazy) = new_lazy_markdown_decorations(buffer.line_count());

        let parsed = parse_lazy_markdown_range(&buffer, &mut decorations, &mut lazy, 600..601)
            .expect("long paragraph parsed");
        assert_eq!(parsed.start, 0);
        assert!(parsed.end > 600);
        for line in parsed {
            assert_eq!(decorations[line], full[line], "line {line}");
        }
    }

    fn assert_lazy_front_matter_matches_full(source: &str, requested: std::ops::Range<usize>) {
        let buffer = Buffer::from_text(source);
        let full = parse_decorations(source);
        let span = super::leading_front_matter_line_range(&buffer).unwrap();
        let (mut decorations, mut lazy) = new_lazy_markdown_decorations(buffer.line_count());
        let parsed = parse_lazy_markdown_range(&buffer, &mut decorations, &mut lazy, requested)
            .expect("frontmatter parsed");
        assert_eq!(parsed.start, 0);
        assert!(parsed.end >= span.end);
        for line in span.clone() {
            assert_eq!(
                format!("{:?}", decorations[line]),
                format!("{:?}", full[line]),
                "line {line}"
            );
        }
        assert!(parse_lazy_markdown_range(&buffer, &mut decorations, &mut lazy, 0..1).is_none());
        parse_lazy_markdown_range(&buffer, &mut decorations, &mut lazy, 0..buffer.line_count());
        assert_eq!(format!("{decorations:#?}"), format!("{full:#?}"));
        assert!(
            parse_lazy_markdown_range(&buffer, &mut decorations, &mut lazy, 0..buffer.line_count())
                .is_none()
        );
    }

    #[test]
    fn lazy_front_matter_does_not_leak_code_or_reference_context_into_body() {
        for newline in ["\n", "\r\n"] {
            let source = "---\ndescription: |\n  ```\n\n  [hidden]: https://hidden.example\n\n---\n\n# Body\n\n[label][hidden]".replace('\n', newline);
            assert_lazy_front_matter_matches_full(&source, 8..9);
            let buffer = Buffer::from_text(&source);
            let (mut decorations, mut lazy) = new_lazy_markdown_decorations(buffer.line_count());
            parse_lazy_markdown_range(&buffer, &mut decorations, &mut lazy, 8..buffer.line_count());
            assert_eq!(decorations[8].block_type, BlockType::Heading(1));
            assert!(
                decorations[10]
                    .inline_spans
                    .iter()
                    .all(|span| span.kind != crate::markdown::InlineKind::Link)
            );
        }
    }

    #[test]
    fn lazy_markdown_front_matter_keeps_blanks_inside_scalar_and_list() {
        let mut lines = vec!["---".to_string(), "description: |".to_string()];
        for line in 0..145 {
            lines.push(if matches!(line, 30 | 70 | 130) {
                String::new()
            } else {
                format!("  scalar {line}")
            });
        }
        lines.extend(
            [
                "  ---",
                "items:",
                "  - first",
                "",
                "  - true",
                "enabled: TRUE",
                "---",
                "",
                "# Body",
                "",
                "text",
            ]
            .map(str::to_string),
        );
        assert_lazy_front_matter_matches_full(&lines.join("\n"), 140..141);
    }

    #[test]
    fn lazy_markdown_front_matter_keeps_long_blocks_across_chunks() {
        for (opening, closing) in [("---", "---"), ("\u{feff}---", "..."), ("-", "-")] {
            let mut lines = vec![opening.to_string(), "description: |".to_string()];
            for line in 0..1_300 {
                lines.push(if matches!(line, 180 | 600 | 900) {
                    String::new()
                } else {
                    format!("  literal {line}")
                });
            }
            lines.extend(
                [
                    "  ---",
                    "items:",
                    "  - first",
                    "",
                    "  - false",
                    "enabled: true",
                    closing,
                    "",
                    "# Body",
                    "",
                ]
                .map(str::to_string),
            );
            for line in 0..300 {
                lines.push(if line % 2 == 0 {
                    format!("paragraph {line}")
                } else {
                    String::new()
                });
            }
            assert_lazy_front_matter_matches_full(&lines.join("\n"), 800..801);
        }
    }

    #[test]
    fn lazy_markdown_front_matter_delimiter_edits_clear_old_metadata() {
        let mut lines = vec!["---".to_string(), "description: |".to_string()];
        for line in 0..1_300 {
            lines.push(if line == 600 {
                String::new()
            } else {
                format!("  literal {line}")
            });
        }
        lines.extend(["---", "", "# Body", "", "text"].map(str::to_string));
        let source = lines.join("\n");
        for (line, replacement) in [(0, "--"), (702, "---"), (1_302, "--")] {
            let mut buffer = Buffer::from_text(&source);
            let (mut decorations, mut lazy) = new_lazy_markdown_decorations(buffer.line_count());
            parse_lazy_markdown_range(&buffer, &mut decorations, &mut lazy, 0..buffer.line_count());
            assert!(decorations[800].front_matter.is_some());
            buffer.replace(buffer.line_start(line)..buffer.line_end(line), replacement);
            lazy.invalidate_range(line..line + 1);
            parse_lazy_markdown_range(&buffer, &mut decorations, &mut lazy, line..line + 1);
            parse_lazy_markdown_range(&buffer, &mut decorations, &mut lazy, 0..buffer.line_count());
            let full = parse_decorations(buffer.text());
            assert_eq!(
                format!("{decorations:#?}"),
                format!("{full:#?}"),
                "edited delimiter on line {line}"
            );
        }
    }

    #[test]
    fn incremental_markdown_front_matter_edits_fall_back_to_full_parse() {
        let source = "---\ndescription: |\n  first\n\n  second\nitems:\n  - true\n\n  - false\nenabled: TRUE\n---\n\n# Body\n\ntext\n";
        for edited in [
            source.replacen("second", "changed", 1),
            source.replacen("- true", "- false", 1),
            source.replacen("TRUE", "FALSE", 1),
            source.replacen("description: |", "description: >", 1),
            source.replacen("---", "--", 1),
            source.replace("TRUE\n---", "TRUE\n..."),
            source.replace("TRUE\n---", "TRUE\n--"),
        ] {
            assert!(!assert_incremental_matches_full(source, &edited));
            let buffer = Buffer::from_text(&edited);
            let full = parse_decorations(&edited);
            let result = compute_incremental_markdown_decorations(
                parse_decorations(source),
                &buffer,
                buffer.line_count(),
                Buffer::from_text(source).line_count(),
                0,
                buffer.line_count(),
                edited.len() as isize - source.len() as isize,
            )
            .map(|(decorations, _)| decorations)
            .unwrap_or_else(|_| parse_decorations(buffer.text()));
            assert_eq!(format!("{result:#?}"), format!("{full:#?}"));
        }
        assert!(assert_incremental_matches_full(
            source,
            &source.replace("text", "body text")
        ));
        let compact = source.replace("---", "-");
        assert!(!assert_incremental_matches_full(
            &compact,
            &compact.replacen("TRUE", "FALSE", 1)
        ));
    }

    #[test]
    fn lazy_markdown_local_edits_preserve_cached_fence_ranges() {
        let mut lazy = LazyMarkdownDecorations::new(512);
        lazy.fenced_code_spans = Some(vec![10..40]);
        lazy.invalidate_range(20..21);

        assert_eq!(lazy.fenced_code_spans, Some(vec![10..40]));
    }

    #[test]
    fn lazy_markdown_structural_edits_shift_cached_fence_ranges() {
        let mut lazy = LazyMarkdownDecorations::new(512);
        lazy.fenced_code_spans = Some(vec![10..40, 80..90]);

        lazy.resize_after_structural_edit(513, 20, 21, 22);

        assert_eq!(lazy.fenced_code_spans, Some(vec![10..41, 81..91]));
    }

    #[test]
    fn lazy_markdown_structural_edits_before_fences_shift_whole_ranges() {
        let mut lazy = LazyMarkdownDecorations::new(512);
        lazy.fenced_code_spans = Some(vec![10..40, 80..90]);

        lazy.resize_after_structural_edit(511, 4, 6, 5);

        assert_eq!(lazy.fenced_code_spans, Some(vec![9..39, 79..89]));
    }

    #[test]
    fn incremental_markdown_matches_full_for_reference_link_with_external_def() {
        // A reference-style link usage in the edited window whose definition
        // lives far above (outside the window) must still resolve to a link.
        // The prepend-definitions logic makes the isolated window parse match
        // the full-document parse.
        assert!(assert_incremental_matches_full(
            "[site]: https://example.com\n\nintro\n\nsee [the site][site] now\n\nmore text\n\nend\n",
            "[site]: https://example.com\n\nintro\n\nsee [the site][site] today\n\nmore text\n\nend\n",
        ));
    }

    #[test]
    fn incremental_markdown_matches_full_for_footnote_with_external_def() {
        // A footnote reference in the edited window whose definition lives
        // elsewhere must still resolve as a footnote.
        assert!(assert_incremental_matches_full(
            "intro[^a]\n\npara one\n\npara two\n\n[^a]: the footnote text\n",
            "intro[^a]\n\npara ONE\n\npara two\n\n[^a]: the footnote text\n",
        ));
    }

    #[test]
    fn incremental_markdown_matches_full_for_code_block_edit() {
        // Editing a line inside a fence whose blank-line block boundary lies
        // outside the fence: the window grows to include the whole fence, so
        // incremental parsing is valid and must match the full parse.
        assert!(assert_incremental_matches_full(
            "intro\n\n```rust\nlet a = 1;\nlet b = 2;\n```\n\nend\n",
            "intro\n\n```rust\nlet a = 1;\nlet b = 22;\n```\n\nend\n",
        ));
    }

    #[test]
    fn incremental_markdown_falls_back_inside_code_block_with_inner_blank() {
        // A fenced code block that contains a blank line: editing a line below
        // that inner blank means the blank-line block-boundary walk would stop
        // *inside* the fence. The function must bail (return None) so the caller
        // performs a full parse.
        let old_text = "intro\n\n```text\nline a\n\nline b\nline c\n```\n\nend\n";
        let new_text = "intro\n\n```text\nline a\n\nline b\nline cc\n```\n\nend\n";
        let new_buffer = Buffer::from_text(new_text);
        let old_decorations = parse_decorations(old_text);
        // Edited line index 6 ("line c"), single-line replacement, +1 byte.
        let result =
            compute_incremental_markdown_decorations(old_decorations, &new_buffer, 7, 7, 6, 7, 1);
        assert!(
            result.is_err(),
            "expected fall back to full parse for edit below an inner-blank code-block line"
        );
    }

    #[test]
    fn text_tab_is_dirty_detects_saved_file_revert() {
        assert!(text_tab_is_dirty(Some("hello"), "hello world"));
        assert!(!text_tab_is_dirty(Some("hello"), "hello"));
    }

    #[test]
    fn text_tab_is_dirty_treats_empty_untitled_buffer_as_clean() {
        assert!(text_tab_is_dirty(None, "draft"));
        assert!(!text_tab_is_dirty(None, ""));
    }

    #[test]
    fn line_display_transfer_includes_merged_line_after_newline_delete() {
        let buffer = Buffer::from_text("alpha\nbeta\ngamma");
        let range = buffer.line_end(0)..buffer.line_start(1);

        assert_eq!(
            line_display_transfer_line_bounds(&buffer, &range, ""),
            (0, 2, 1)
        );
    }

    #[test]
    fn line_display_transfer_refreshes_shifted_neighbor_after_whole_line_delete() {
        let buffer = Buffer::from_text("alpha\nbeta\ngamma");
        let range = buffer.line_start(1)..buffer.line_start(2);

        assert_eq!(
            line_display_transfer_line_bounds(&buffer, &range, ""),
            (1, 3, 2)
        );
    }

    #[test]
    fn line_display_transfer_keeps_inline_edit_bounds_local() {
        let buffer = Buffer::from_text("alpha\nbeta\ngamma");
        let range = 1..3;

        assert_eq!(
            line_display_transfer_line_bounds(&buffer, &range, "LP"),
            (0, 1, 1)
        );
    }

    #[test]
    fn markdown_plain_structural_transfer_accepts_ordinary_newline_edits() {
        let insert_buffer = Buffer::from_text("alpha beta\ngamma");
        let insert_decorations = parse_decorations(insert_buffer.text());
        let insert_at = "alpha".len();
        assert!(markdown_plain_structural_edit_is_safe(
            &insert_buffer,
            &insert_decorations,
            &(insert_at..insert_at),
            "\n",
            0,
            1,
        ));

        let delete_buffer = Buffer::from_text("alpha\nbeta\ngamma");
        let delete_decorations = parse_decorations(delete_buffer.text());
        let delete_range = delete_buffer.line_end(0)..delete_buffer.line_start(1);
        assert!(markdown_plain_structural_edit_is_safe(
            &delete_buffer,
            &delete_decorations,
            &delete_range,
            "",
            0,
            2,
        ));
    }

    #[test]
    fn markdown_plain_structural_transfer_rejects_new_markdown_syntax() {
        let split_buffer = Buffer::from_text("prefix# heading\nend");
        let split_decorations = parse_decorations(split_buffer.text());
        let split_at = "prefix".len();
        assert!(!markdown_plain_structural_edit_is_safe(
            &split_buffer,
            &split_decorations,
            &(split_at..split_at),
            "\n",
            0,
            1,
        ));

        let merge_buffer = Buffer::from_text("#\n heading\nend");
        let merge_decorations = parse_decorations(merge_buffer.text());
        let merge_range = merge_buffer.line_end(0)..merge_buffer.line_start(1);
        assert!(!markdown_plain_structural_edit_is_safe(
            &merge_buffer,
            &merge_decorations,
            &merge_range,
            "",
            0,
            2,
        ));
    }

    #[test]
    fn unique_import_path_appends_incrementing_suffix_on_conflict() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let directory = temp_dir.path();
        moeka_fs::local::native::write(directory.join("20260507153045.png"), b"one")
            .expect("write first");
        moeka_fs::local::native::write(directory.join("20260507153045-1.png"), b"two")
            .expect("write second");

        let next_path = unique_import_path(directory, "20260507153045", Some("png"));

        assert_eq!(
            next_path.file_name().and_then(|name| name.to_str()),
            Some("20260507153045-2.png")
        );
    }

    #[test]
    fn split_markdown_target_extracts_path_and_anchor() {
        assert_eq!(
            split_markdown_target("notes/file.md#intro"),
            ("notes/file.md", Some("intro"))
        );
        assert_eq!(split_markdown_target("#intro"), ("", Some("intro")));
        assert_eq!(
            split_markdown_target("notes/file.md"),
            ("notes/file.md", None)
        );
    }

    #[test]
    fn heading_matches_anchor_supports_slug_and_explicit_id() {
        assert!(heading_matches_anchor("## Hello World", "hello-world"));
        assert!(heading_matches_anchor("## 标题 {#custom-id}", "custom-id"));
    }

    #[test]
    fn resolve_markdown_target_path_strips_fragment_and_prefers_current_file_dir() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let notes_dir = temp_dir.path().join("notes");
        moeka_fs::local::native::create_dir_all(&notes_dir).expect("mkdir");
        let current_file = notes_dir.join("current.md");
        let linked_file = notes_dir.join("other.md");
        moeka_fs::local::native::write(&current_file, b"# current").expect("write current");
        moeka_fs::local::native::write(&linked_file, b"# other").expect("write other");

        let resolved = resolve_markdown_target_path(
            temp_dir.path(),
            Some(current_file.as_path()),
            "other.md#intro",
        );

        assert_eq!(resolved.as_deref(), Some(linked_file.as_path()));
    }

    #[test]
    fn normalize_ordered_list_numbers_fixes_gap_after_deleted_item() {
        let mut buffer = Buffer::from_text("1. one\n3. three\n4. four\n");

        normalize_ordered_list_numbers_in_buffer(&mut buffer);

        assert_eq!(buffer.text(), "1. one\n2. three\n3. four\n");
    }

    #[test]
    fn normalize_ordered_list_numbers_includes_tasks_and_preserves_markers() {
        let mut buffer = Buffer::from_text("1. [x] first\n4. [ ] second\n7. ordinary\n");
        assert!(super::normalize_ordered_list_numbers_in_buffer(&mut buffer).is_some());
        assert_eq!(buffer.text(), "1. [x] first\n2. [ ] second\n3. ordinary\n");
    }

    #[test]
    fn normalize_ordered_list_numbers_keeps_outer_sequence_across_nested_content() {
        let mut buffer = Buffer::from_text("1. one\n   - child\n4. four\n");

        normalize_ordered_list_numbers_in_buffer(&mut buffer);

        assert_eq!(buffer.text(), "1. one\n   - child\n2. four\n");
    }

    #[test]
    fn normalize_ordered_lists_preserves_start_after_fence() {
        let text = "1. x\n```\n```\n2. x\n3. x\n45";
        let mut buffer = Buffer::from_text(text);
        assert!(normalize_ordered_list_numbers_in_buffer(&mut buffer).is_none());
        assert_eq!(buffer.text(), text);
    }

    #[test]
    fn normalize_ordered_lists_continues_from_explicit_start() {
        let mut buffer = Buffer::from_text("1. x\n```\n```\n2. x\n4. x\n");
        normalize_ordered_list_numbers_in_buffer(&mut buffer);
        assert_eq!(buffer.text(), "1. x\n```\n```\n2. x\n3. x\n");
    }

    #[test]
    fn normalize_ordered_lists_does_not_rewrite_code_contents() {
        let text =
            "1. x\n```\n7. example\n9. example\n```\n\nparagraph\n\n    7. code\n    9. code\n";
        let mut buffer = Buffer::from_text(text);
        normalize_ordered_list_numbers_in_buffer(&mut buffer);
        assert_eq!(buffer.text(), text);
    }

    #[test]
    fn normalize_ordered_lists_preserves_nested_explicit_start() {
        let mut buffer = Buffer::from_text("3. outer\n\n   5. child\n   9. child\n7. outer\n");
        normalize_ordered_list_numbers_in_buffer(&mut buffer);
        assert_eq!(
            buffer.text(),
            "3. outer\n\n   5. child\n   6. child\n7. outer\n"
        );
    }
}
