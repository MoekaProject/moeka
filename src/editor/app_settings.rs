use std::path::{Path, PathBuf};

use crate::i18n::{UiLanguage, default_language_code};
use crate::theme::{EditorThemeMode, Theme, ThemeKind};

use super::{
    ChatAgentCli, FileListDisplayMode, SidebarSortMode, TerminalCursorShape, config_store,
};

/// How the light/dark appearance is chosen. `Manual` keeps whatever theme the
/// user last picked; `Auto` mirrors the OS appearance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ThemeMode {
    Auto,
    Manual,
}

impl ThemeMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
        }
    }

    fn from_str(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "manual" | "light" | "dark" => Some(Self::Manual),
            _ => None,
        }
    }
}

#[derive(serde::Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum MinimapPosition {
    Left,
    #[default]
    Right,
    Off,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum MinimapSide {
    Left,
    #[default]
    Right,
}

impl MinimapSide {
    pub(crate) fn position(self) -> MinimapPosition {
        match self {
            Self::Left => MinimapPosition::Left,
            Self::Right => MinimapPosition::Right,
        }
    }
}

impl MinimapPosition {
    pub(crate) const ALL: [Self; 3] = [Self::Left, Self::Right, Self::Off];

    pub(crate) fn is_visible(self) -> bool {
        self != Self::Off
    }

    pub(crate) fn side(self) -> Option<MinimapSide> {
        match self {
            Self::Left => Some(MinimapSide::Left),
            Self::Right => Some(MinimapSide::Right),
            Self::Off => None,
        }
    }

    pub(crate) fn toggled(self, last_side: Option<MinimapSide>) -> Self {
        if self.is_visible() {
            Self::Off
        } else {
            last_side.unwrap_or_default().position()
        }
    }
}

impl<'de> serde::Deserialize<'de> for MinimapPosition {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PositionVisitor;
        impl serde::de::Visitor<'_> for PositionVisitor {
            type Value = MinimapPosition;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("left, right, off, or a legacy boolean")
            }

            fn visit_bool<E: serde::de::Error>(self, visible: bool) -> Result<Self::Value, E> {
                Ok(if visible {
                    MinimapPosition::Right
                } else {
                    MinimapPosition::Off
                })
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                match value {
                    "left" => Ok(MinimapPosition::Left),
                    "right" => Ok(MinimapPosition::Right),
                    "off" => Ok(MinimapPosition::Off),
                    _ => Err(E::unknown_variant(value, &["left", "right", "off"])),
                }
            }
        }
        deserializer.deserialize_any(PositionVisitor)
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub(crate) struct AppSettings {
    #[serde(default)]
    pub ui_corners: crate::style::UiCorners,
    #[serde(default = "default_theme")]
    pub theme: String,
    /// `auto` follows the system appearance; `light`/`dark` pin it.
    #[serde(default = "default_stored_theme_mode")]
    pub theme_mode: String,
    #[serde(default = "default_dark_theme")]
    pub dark_theme: String,
    #[serde(default = "default_light_theme")]
    pub light_theme: String,
    #[serde(default = "default_dark_editor_theme_mode")]
    pub dark_editor_theme_mode: String,
    #[serde(default = "default_light_editor_theme_mode")]
    pub light_editor_theme_mode: String,
    #[serde(default = "default_editor_theme_mode")]
    pub editor_theme_mode: String,
    #[serde(default = "default_ui_font")]
    pub ui_font: String,
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default = "default_ui_scale")]
    pub ui_scale: f32,
    #[serde(default = "default_body_latin_font")]
    pub body_latin_font: String,
    #[serde(default = "default_body_cjk_font")]
    pub body_cjk_font: String,
    #[serde(default = "default_code_font")]
    pub code_font: String,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    #[serde(default = "default_line_height")]
    pub line_height: f32,
    #[serde(default = "default_letter_spacing")]
    pub letter_spacing: f32,
    #[serde(default = "default_editor_content_width")]
    pub editor_content_width: f32,
    #[serde(default = "default_sidebar_sort_mode")]
    pub sidebar_sort_mode: String,
    #[serde(default = "default_file_list_display_mode")]
    pub file_list_display_mode: String,
    #[serde(default)]
    pub file_list_width: Option<f32>,
    #[serde(default)]
    pub workspace_search_width: Option<f32>,
    #[serde(default = "default_file_list_visible")]
    pub file_list_visible: bool,
    #[serde(default = "default_date_time_format")]
    pub date_time_format: String,
    #[serde(default, skip_serializing)]
    pub starred_files: Vec<PathBuf>,
    #[serde(default, skip_serializing)]
    pub starred_resources: Vec<moeka_fs::path::ResourcePath>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_stars: Vec<WorkspaceStars>,
    #[serde(default = "default_outline_rail_visible")]
    pub outline_rail_visible: bool,
    #[serde(default, alias = "minimap_visible")]
    pub minimap_position: MinimapPosition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimap_last_side: Option<MinimapSide>,
    #[serde(default = "default_show_whitespace")]
    pub show_whitespace: bool,
    #[serde(default = "default_highlight_line_background")]
    pub highlight_line_background: bool,
    #[serde(default)]
    pub default_left_align: bool,
    #[serde(default)]
    pub default_source_mode: bool,
    #[serde(default = "default_simple_mode")]
    pub simple_mode: bool,
    #[serde(default)]
    pub auto_save: bool,
    #[serde(default = "default_auto_pairing")]
    pub auto_pairing: bool,
    #[serde(default = "default_attachment_location")]
    pub attachment_location: String,
    #[serde(default = "default_attachment_folder")]
    pub attachment_folder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_folder_template: Option<String>,
    #[serde(default = "default_link_syntax")]
    pub link_syntax: String,
    #[serde(default = "default_link_path_style")]
    pub link_path_style: String,
    #[serde(default)]
    pub attachment_external_folder: String,
    #[serde(default)]
    pub attachment_external_folder_bookmark: String,
    #[serde(default = "default_terminal_cursor_shape")]
    pub terminal_cursor_shape: String,
    #[serde(default = "default_terminal_copy_on_select")]
    pub terminal_copy_on_select: bool,
    #[serde(default = "default_terminal_launch_command")]
    pub terminal_launch_command: String,
    #[serde(default = "default_terminal_command_args")]
    pub terminal_command_args: String,
    /// Terminal font family; empty means "follow the editor code font".
    #[serde(default)]
    pub terminal_font: String,
    #[serde(default = "default_terminal_font_size")]
    pub terminal_font_size: f32,
    #[serde(default = "default_sidebar_always_dark")]
    pub sidebar_always_dark: bool,
    /// User keybinding overrides: command id (see `CommandId::config_key`) to
    /// gpui keystroke string, e.g. `save: cmd-shift-s`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub keybindings: std::collections::BTreeMap<String, String>,
}

fn default_theme() -> String {
    "One Dark".to_string()
}

/// Settings files written before the auto mode existed keep their explicit
/// light/dark choice; only fresh installs (see `Default`) start on auto.
fn default_stored_theme_mode() -> String {
    ThemeMode::Manual.as_str().to_string()
}

fn default_dark_theme() -> String {
    "One Dark".to_string()
}

fn default_light_theme() -> String {
    "Porcelain Mist".to_string()
}

fn default_ui_font() -> String {
    crate::platform::fonts::MONOSPACE.to_string()
}

fn default_language() -> String {
    default_language_code()
}

fn default_editor_theme_mode() -> String {
    EditorThemeMode::Colorful.as_str().to_string()
}

fn default_dark_editor_theme_mode() -> String {
    EditorThemeMode::Colorful.as_str().to_string()
}

fn default_light_editor_theme_mode() -> String {
    EditorThemeMode::Colorful.as_str().to_string()
}

fn default_ui_scale() -> f32 {
    1.2
}

fn default_body_latin_font() -> String {
    crate::platform::fonts::MONOSPACE.to_string()
}

fn default_body_cjk_font() -> String {
    crate::platform::fonts::MONOSPACE.to_string()
}

fn default_code_font() -> String {
    crate::platform::fonts::MONOSPACE.to_string()
}

fn default_font_size() -> f32 {
    15.0
}

fn default_line_height() -> f32 {
    1.7
}

fn default_letter_spacing() -> f32 {
    1.0
}

fn default_editor_content_width() -> f32 {
    700.0
}

fn default_sidebar_sort_mode() -> String {
    "created_desc".to_string()
}

fn default_file_list_display_mode() -> String {
    "title".to_string()
}

fn default_date_time_format() -> String {
    "%Y-%m-%d %H:%M".to_string()
}

fn default_file_list_visible() -> bool {
    true
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub(crate) struct WorkspaceStars {
    pub workspace: super::workspace_strip::WorkspaceKey,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<moeka_fs::path::ResourcePath>,
    #[serde(default)]
    pub collapsed: bool,
}

fn default_outline_rail_visible() -> bool {
    true
}

fn default_show_whitespace() -> bool {
    false
}

fn default_highlight_line_background() -> bool {
    true
}

fn default_simple_mode() -> bool {
    true
}

fn default_attachment_location() -> String {
    "workspace_folder".to_string()
}

fn default_attachment_folder() -> String {
    "attachments".to_string()
}

fn default_link_syntax() -> String {
    "markdown".to_string()
}

fn default_link_path_style() -> String {
    "relative".to_string()
}

fn default_terminal_cursor_shape() -> String {
    TerminalCursorShape::default().as_str().to_string()
}

fn default_terminal_copy_on_select() -> bool {
    true
}

fn default_terminal_launch_command() -> String {
    ChatAgentCli::Terminal.settings_value().to_string()
}

fn default_terminal_command_args() -> String {
    ChatAgentCli::Terminal.command_name().to_string()
}

fn default_terminal_font_size() -> f32 {
    12.0
}

fn default_sidebar_always_dark() -> bool {
    true
}

fn default_auto_pairing() -> bool {
    true
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            ui_corners: crate::style::UiCorners::default(),
            theme: default_theme(),
            theme_mode: ThemeMode::Auto.as_str().to_string(),
            dark_theme: default_dark_theme(),
            light_theme: default_light_theme(),
            dark_editor_theme_mode: default_dark_editor_theme_mode(),
            light_editor_theme_mode: default_light_editor_theme_mode(),
            editor_theme_mode: default_editor_theme_mode(),
            ui_font: default_ui_font(),
            language: default_language(),
            ui_scale: default_ui_scale(),
            body_latin_font: default_body_latin_font(),
            body_cjk_font: default_body_cjk_font(),
            code_font: default_code_font(),
            font_size: default_font_size(),
            line_height: default_line_height(),
            letter_spacing: default_letter_spacing(),
            editor_content_width: default_editor_content_width(),
            sidebar_sort_mode: default_sidebar_sort_mode(),
            file_list_display_mode: default_file_list_display_mode(),
            file_list_width: None,
            workspace_search_width: None,
            file_list_visible: default_file_list_visible(),
            date_time_format: default_date_time_format(),
            starred_files: Vec::new(),
            starred_resources: Vec::new(),
            workspace_stars: Vec::new(),
            outline_rail_visible: default_outline_rail_visible(),
            minimap_position: MinimapPosition::default(),
            minimap_last_side: None,
            show_whitespace: default_show_whitespace(),
            highlight_line_background: default_highlight_line_background(),
            default_left_align: false,
            default_source_mode: false,
            simple_mode: default_simple_mode(),
            auto_save: false,
            auto_pairing: default_auto_pairing(),
            attachment_location: default_attachment_location(),
            attachment_folder: default_attachment_folder(),
            attachment_folder_template: None,
            link_syntax: default_link_syntax(),
            link_path_style: default_link_path_style(),
            attachment_external_folder: String::new(),
            attachment_external_folder_bookmark: String::new(),
            terminal_cursor_shape: default_terminal_cursor_shape(),
            terminal_copy_on_select: default_terminal_copy_on_select(),
            terminal_launch_command: default_terminal_launch_command(),
            terminal_command_args: default_terminal_command_args(),
            terminal_font: String::new(),
            terminal_font_size: default_terminal_font_size(),
            sidebar_always_dark: default_sidebar_always_dark(),
            keybindings: std::collections::BTreeMap::new(),
        }
    }
}

impl AppSettings {
    pub(crate) fn ui_style_spec(&self) -> crate::style::UiStyleSpec {
        crate::style::UiStyleSpec {
            appearance: crate::style::UiAppearance {
                corners: self.ui_corners,
            },
            ..Default::default()
        }
    }

    pub(crate) fn effective_editor_font_size(&self) -> f32 {
        (self.font_size - 1.0).clamp(9.0, 29.0)
    }

    pub(crate) fn effective_terminal_font_size(&self) -> f32 {
        self.terminal_font_size.clamp(8.0, 32.0)
    }

    pub(crate) fn effective_editor_content_width(&self) -> f32 {
        self.editor_content_width.round().clamp(320.0, 1600.0)
    }

    pub(crate) fn terminal_cursor_shape(&self) -> TerminalCursorShape {
        TerminalCursorShape::from_str(&self.terminal_cursor_shape).unwrap_or_default()
    }

    pub(crate) fn terminal_launch_cli(&self) -> ChatAgentCli {
        ChatAgentCli::from_settings_value(&self.terminal_launch_command)
            .unwrap_or(ChatAgentCli::Terminal)
    }

    pub(crate) fn attachment_policy(&self) -> super::AttachmentPolicy {
        let mut policy = super::AttachmentPolicy::from_settings(
            &self.attachment_location,
            &self.attachment_folder,
            &self.attachment_external_folder,
            &self.link_syntax,
            &self.link_path_style,
            false,
        );
        policy.folder_template = self.attachment_folder_template.clone();
        policy
    }

    pub(crate) fn attachment_base_location(&self) -> &'static str {
        match self.attachment_location.as_str() {
            "workspace_root" | "workspace_folder" => "workspace_root",
            "external_folder" => "external_folder",
            _ => "current_file",
        }
    }

    pub(crate) fn effective_attachment_folder_template(&self) -> String {
        self.attachment_folder_template.clone().unwrap_or_else(|| {
            if matches!(
                self.attachment_location.as_str(),
                "workspace_folder" | "current_file_subfolder"
            ) {
                self.attachment_folder.replace('$', "$$")
            } else {
                String::new()
            }
        })
    }

    pub(crate) fn workspace_link_policy(&self) -> super::AttachmentPolicy {
        super::AttachmentPolicy::from_settings(
            "workspace_folder",
            &self.attachment_folder,
            "",
            &self.link_syntax,
            &self.link_path_style,
            false,
        )
    }

    pub(crate) fn load() -> Self {
        config_store::load_settings()
    }

    pub(crate) fn save(&self) {
        config_store::save_settings(self);
    }

    pub(crate) fn theme_kind(&self) -> ThemeKind {
        Self::parse_theme_kind(&self.theme).unwrap_or_else(|| {
            if self.theme.eq_ignore_ascii_case("light") {
                self.light_theme_kind()
            } else {
                self.dark_theme_kind()
            }
        })
    }

    pub(crate) fn theme_mode(&self) -> ThemeMode {
        ThemeMode::from_str(&self.theme_mode).unwrap_or(ThemeMode::Manual)
    }

    pub(crate) fn ui_language(&self) -> UiLanguage {
        UiLanguage::from_code(&self.language).unwrap_or_else(crate::i18n::detect_system_language)
    }

    pub(crate) fn ui_theme_for(&self, editor_theme_kind: ThemeKind) -> Theme {
        editor_theme_kind.build()
    }

    pub(crate) fn dark_theme_kind(&self) -> ThemeKind {
        match Self::parse_theme_kind(&self.dark_theme) {
            Some(kind) if kind.is_dark() => kind,
            _ => match Self::parse_theme_kind(&self.theme) {
                Some(kind) if kind.is_dark() => kind,
                _ => ThemeKind::OneDark,
            },
        }
    }

    pub(crate) fn light_theme_kind(&self) -> ThemeKind {
        match Self::parse_theme_kind(&self.light_theme) {
            Some(kind) if !kind.is_dark() => kind,
            _ => match Self::parse_theme_kind(&self.theme) {
                Some(kind) if !kind.is_dark() => kind,
                _ => ThemeKind::PorcelainMist,
            },
        }
    }

    fn parse_theme_kind(value: &str) -> Option<ThemeKind> {
        ThemeKind::dark_themes()
            .iter()
            .chain(ThemeKind::light_themes())
            .copied()
            .find(|kind| kind.label() == value)
    }

    pub(crate) fn sidebar_sort_mode(&self) -> SidebarSortMode {
        match self.sidebar_sort_mode.as_str() {
            "created_asc" => SidebarSortMode::CreatedAsc,
            "name_asc" => SidebarSortMode::NameAsc,
            "name_desc" => SidebarSortMode::NameDesc,
            "type" => SidebarSortMode::Type,
            _ => SidebarSortMode::CreatedDesc,
        }
    }

    pub(crate) fn editor_theme_mode(&self) -> EditorThemeMode {
        EditorThemeMode::from_str(&self.editor_theme_mode).unwrap_or(EditorThemeMode::Colorful)
    }

    pub(crate) fn dark_editor_theme_mode(&self) -> EditorThemeMode {
        EditorThemeMode::from_str(&self.dark_editor_theme_mode)
            .or_else(|| {
                self.theme_kind()
                    .is_dark()
                    .then(|| self.editor_theme_mode())
            })
            .unwrap_or(EditorThemeMode::Colorful)
    }

    pub(crate) fn light_editor_theme_mode(&self) -> EditorThemeMode {
        EditorThemeMode::from_str(&self.light_editor_theme_mode)
            .or_else(|| (!self.theme_kind().is_dark()).then(|| self.editor_theme_mode()))
            .unwrap_or(EditorThemeMode::Colorful)
    }

    pub(crate) fn editor_theme_mode_for_appearance(&self, is_dark: bool) -> EditorThemeMode {
        if is_dark {
            self.dark_editor_theme_mode()
        } else {
            self.light_editor_theme_mode()
        }
    }

    pub(crate) fn set_editor_theme_mode_for_appearance(
        &mut self,
        is_dark: bool,
        mode: EditorThemeMode,
    ) {
        if is_dark {
            self.dark_editor_theme_mode = mode.as_str().to_string();
        } else {
            self.light_editor_theme_mode = mode.as_str().to_string();
        }
        self.editor_theme_mode = mode.as_str().to_string();
    }

    pub(crate) fn set_sidebar_sort_mode(&mut self, mode: SidebarSortMode) {
        self.sidebar_sort_mode = match mode {
            SidebarSortMode::CreatedDesc => "created_desc",
            SidebarSortMode::CreatedAsc => "created_asc",
            SidebarSortMode::NameAsc => "name_asc",
            SidebarSortMode::NameDesc => "name_desc",
            SidebarSortMode::Type => "type",
        }
        .to_string();
    }

    pub(crate) fn file_list_display_mode(&self) -> FileListDisplayMode {
        match self.file_list_display_mode.as_str() {
            "file_name" => FileListDisplayMode::FileName,
            _ => FileListDisplayMode::Title,
        }
    }

    pub(crate) fn set_file_list_display_mode(&mut self, mode: FileListDisplayMode) {
        self.file_list_display_mode = match mode {
            FileListDisplayMode::Title => "title",
            FileListDisplayMode::FileName => "file_name",
        }
        .to_string();
    }

    pub(crate) fn date_time_format(&self) -> &str {
        if self.date_time_format.trim().is_empty() {
            "%Y-%m-%d %H:%M"
        } else {
            &self.date_time_format
        }
    }

    pub(crate) fn set_date_time_format(&mut self, format: String) {
        self.date_time_format = format;
    }

    pub(crate) fn stars_for(
        &self,
        workspace: &super::workspace_strip::WorkspaceKey,
    ) -> Option<&WorkspaceStars> {
        self.workspace_stars
            .iter()
            .find(|entry| &entry.workspace == workspace)
    }

    pub(crate) fn stars_for_mut(
        &mut self,
        workspace: &super::workspace_strip::WorkspaceKey,
    ) -> &mut WorkspaceStars {
        if let Some(index) = self
            .workspace_stars
            .iter()
            .position(|entry| &entry.workspace == workspace)
        {
            return &mut self.workspace_stars[index];
        }
        self.workspace_stars.push(WorkspaceStars {
            workspace: workspace.clone(),
            files: Vec::new(),
            resources: Vec::new(),
            collapsed: false,
        });
        self.workspace_stars.last_mut().unwrap()
    }

    pub(crate) fn migrate_legacy_stars(
        &mut self,
        workspace: &super::workspace_strip::WorkspaceKey,
    ) -> bool {
        if self.starred_files.is_empty() && self.starred_resources.is_empty() {
            return false;
        }
        let files = std::mem::take(&mut self.starred_files);
        let resources = std::mem::take(&mut self.starred_resources);
        let entry = self.stars_for_mut(workspace);
        for path in files {
            if !entry.files.contains(&path) {
                entry.files.push(path);
            }
        }
        for resource in resources {
            if !entry.resources.contains(&resource) {
                entry.resources.push(resource);
            }
        }
        true
    }

    pub(crate) fn is_starred_file(
        &self,
        workspace: &super::workspace_strip::WorkspaceKey,
        path: &Path,
    ) -> bool {
        self.stars_for(workspace)
            .is_some_and(|entry| entry.files.iter().any(|candidate| candidate == path))
    }

    pub(crate) fn add_starred_file(
        &mut self,
        workspace: &super::workspace_strip::WorkspaceKey,
        path: PathBuf,
    ) {
        let files = &mut self.stars_for_mut(workspace).files;
        files.retain(|candidate| candidate != &path);
        files.insert(0, path);
    }

    pub(crate) fn remove_starred_file(
        &mut self,
        workspace: &super::workspace_strip::WorkspaceKey,
        path: &Path,
    ) -> bool {
        let Some(entry) = self
            .workspace_stars
            .iter_mut()
            .find(|entry| &entry.workspace == workspace)
        else {
            return false;
        };
        let original_len = entry.files.len();
        entry.files.retain(|candidate| candidate != path);
        entry.files.len() != original_len
    }

    /// An unavailable mount is not evidence of deletion. Only remove duplicate
    /// records here; confirmed deletes/renames use the explicit prefix helpers.
    #[cfg(test)]
    pub(crate) fn prune_missing_starred_files(
        &mut self,
        workspace: &super::workspace_strip::WorkspaceKey,
    ) -> bool {
        let files = &mut self.stars_for_mut(workspace).files;
        let original_len = files.len();
        let mut seen = std::collections::HashSet::new();
        files.retain(|path| seen.insert(path.clone()));
        files.len() != original_len
    }

    pub(crate) fn rename_starred_prefix(&mut self, from: &Path, to: &Path) -> bool {
        let mut changed = false;
        for entry in &mut self.workspace_stars {
            let mut entry_changed = false;
            for path in &mut entry.files {
                if path == from {
                    *path = to.to_path_buf();
                    entry_changed = true;
                    continue;
                }

                if let Ok(relative) = path.strip_prefix(from) {
                    *path = to.join(relative);
                    entry_changed = true;
                }
            }

            if entry_changed {
                let mut deduped = Vec::with_capacity(entry.files.len());
                for path in entry.files.drain(..) {
                    if !deduped.iter().any(|candidate| candidate == &path) {
                        deduped.push(path);
                    }
                }
                entry.files = deduped;
                changed = true;
            }
        }

        changed
    }

    pub(crate) fn remove_starred_prefix(&mut self, prefix: &Path) -> bool {
        let mut changed = false;
        for entry in &mut self.workspace_stars {
            let original_len = entry.files.len();
            entry.files.retain(|path| !path.starts_with(prefix));
            changed |= entry.files.len() != original_len;
        }
        changed
    }
}

pub(crate) fn theme_kind_to_string(kind: ThemeKind) -> String {
    kind.label().to_string()
}

#[cfg(test)]
mod tests {
    use super::{AppSettings, MinimapPosition, theme_kind_to_string};
    use crate::editor::workspace_strip::WorkspaceKey;

    #[test]
    fn auto_pairing_defaults_on_and_persists_off() {
        let legacy: AppSettings = serde_yaml::from_str("{}").unwrap();
        assert!(legacy.auto_pairing);
        let disabled: AppSettings = serde_yaml::from_str("auto_pairing: false").unwrap();
        assert!(!disabled.auto_pairing);
        let restored: AppSettings =
            serde_yaml::from_str(&serde_yaml::to_string(&disabled).unwrap()).unwrap();
        assert!(!restored.auto_pairing);
    }

    #[test]
    fn remote_stars_round_trip_authorities_and_native_units_without_local_paths() {
        use moeka_fs::path::{FilesystemId, NativePath, ResourcePath};
        let legacy: AppSettings = serde_yaml::from_str("{}").unwrap();
        assert!(legacy.starred_resources.is_empty());
        let resources = vec![
            ResourcePath {
                filesystem: FilesystemId::Ssh([1; 32]),
                path: NativePath::Unix(b"/work/bad-\xff.md".to_vec()),
            },
            ResourcePath {
                filesystem: FilesystemId::Ssh([2; 32]),
                path: NativePath::Unix(b"/work/bad-\xff.md".to_vec()),
            },
        ];
        let workspace = WorkspaceKey::Remote {
            destination: "example".into(),
            root: ResourcePath {
                filesystem: FilesystemId::Ssh([1; 32]),
                path: NativePath::unix_absolute("/work").unwrap(),
            },
        };
        let mut settings = AppSettings::default();
        settings.stars_for_mut(&workspace).resources = resources.clone();
        let restored: AppSettings =
            serde_yaml::from_str(&serde_yaml::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.stars_for(&workspace).unwrap().resources, resources);
        assert!(restored.starred_files.is_empty());
    }
    use crate::editor::attachments::{AttachmentLinkSyntax, AttachmentPathStyle};
    use crate::editor::{ChatAgentCli, TerminalCursorShape};
    use crate::theme::{EditorThemeMode, ThemeKind};

    #[test]
    fn legacy_animation_setting_is_ignored_and_not_written_back() {
        let legacy: AppSettings = serde_yaml::from_str("{}").unwrap();
        assert!(legacy.ui_style_spec().animations_enabled);
        let off: AppSettings = serde_yaml::from_str("animations_enabled: false").unwrap();
        assert!(off.ui_style_spec().animations_enabled);
        assert!(
            !serde_yaml::to_string(&off)
                .unwrap()
                .contains("animations_enabled")
        );
    }
    #[test]
    fn interface_appearance_defaults_and_roundtrips_without_changing_document_settings() {
        use crate::style::UiCorners;
        let legacy: AppSettings = serde_yaml::from_str("{}").unwrap();
        assert_eq!(legacy.ui_corners, UiCorners::Half);
        assert_eq!(
            legacy.ui_style_spec().appearance,
            crate::style::UiAppearance::default()
        );
        for corners in UiCorners::ALL {
            let settings = AppSettings {
                ui_corners: corners,
                ..legacy.clone()
            };
            let encoded = serde_yaml::to_string(&settings).unwrap();
            let restored: AppSettings = serde_yaml::from_str(&encoded).unwrap();
            assert_eq!(restored, settings);
            assert_eq!(restored.ui_style_spec().appearance.corners, corners);
            assert_eq!(restored.font_size, legacy.font_size);
            assert_eq!(restored.editor_theme_mode, legacy.editor_theme_mode);
        }
        let old_elevation: AppSettings = serde_yaml::from_str("ui_elevation: true").unwrap();
        assert_eq!(old_elevation, legacy);
        assert!(
            !serde_yaml::to_string(&old_elevation)
                .unwrap()
                .contains("ui_elevation")
        );
        // Configs written while the removed preset existed keep loading.
        let removed: AppSettings = serde_yaml::from_str("ui_style: shadcn").unwrap();
        assert_eq!(removed, legacy);
        let removed_paper: AppSettings = serde_yaml::from_str("ui_look: paper_shell").unwrap();
        assert_eq!(removed_paper, legacy);
        for (old, expected) in [
            ("small", UiCorners::Half),
            ("standard", UiCorners::Half),
            ("large", UiCorners::Full),
        ] {
            let restored: AppSettings =
                serde_yaml::from_str(&format!("ui_corners: {old}")).unwrap();
            assert_eq!(restored.ui_corners, expected);
        }
        assert!(serde_yaml::from_str::<AppSettings>("ui_corners: round").is_err());
    }

    #[test]
    fn starred_pruning_preserves_unknown_offline_paths_and_only_removes_duplicates() {
        let mut settings = AppSettings::default();
        let unknown = std::path::PathBuf::from("offline-workspace/unavailable.md");
        let known = std::path::PathBuf::from("workspace/note.md");
        let workspace = WorkspaceKey::Local("workspace".into());
        settings.stars_for_mut(&workspace).files =
            vec![unknown.clone(), known.clone(), unknown.clone()];
        assert!(settings.prune_missing_starred_files(&workspace));
        assert_eq!(
            settings.stars_for(&workspace).unwrap().files,
            vec![unknown, known]
        );
        assert!(!settings.prune_missing_starred_files(&workspace));
    }

    #[test]
    fn legacy_stars_migrate_once_to_active_workspace_without_cross_workspace_leakage() {
        use moeka_fs::path::{FilesystemId, NativePath, ResourcePath};
        let first = WorkspaceKey::Local("first".into());
        let second = WorkspaceKey::Local("second".into());
        let mut settings: AppSettings =
            serde_yaml::from_str("starred_files:\n  - first/a.md\n  - first/a.md\n").unwrap();
        let remote = ResourcePath {
            filesystem: FilesystemId::Ssh([3; 32]),
            path: NativePath::unix_absolute("/outside/note.md").unwrap(),
        };
        settings.starred_resources = vec![remote.clone(), remote.clone()];
        settings.add_starred_file(&first, "first/a.md".into());
        assert!(settings.migrate_legacy_stars(&first));
        assert!(!settings.migrate_legacy_stars(&second));
        assert_eq!(
            settings.stars_for(&first).unwrap().files,
            vec![std::path::PathBuf::from("first/a.md")]
        );
        assert_eq!(settings.stars_for(&first).unwrap().resources, vec![remote]);
        settings.stars_for_mut(&first).collapsed = true;
        assert!(settings.stars_for(&second).is_none());
        let encoded = serde_yaml::to_string(&settings).unwrap();
        assert!(!encoded.contains("starred_files:"));
        let restored: AppSettings = serde_yaml::from_str(&encoded).unwrap();
        assert_eq!(restored.stars_for(&first), settings.stars_for(&first));
        assert!(!restored.is_starred_file(&second, std::path::Path::new("first/a.md")));
    }

    #[test]
    fn default_left_align_is_off_for_existing_settings_and_roundtrips_when_enabled() {
        let mut json = serde_json::to_value(AppSettings::default()).unwrap();
        json.as_object_mut().unwrap().remove("default_left_align");
        let mut settings: AppSettings = serde_json::from_value(json).unwrap();
        assert!(!settings.default_left_align);
        settings.default_left_align = true;
        let restored: AppSettings =
            serde_json::from_value(serde_json::to_value(settings).unwrap()).unwrap();
        assert!(restored.default_left_align);
    }

    #[test]
    fn curated_theme_names_round_trip() {
        for kind in ThemeKind::dark_themes()
            .iter()
            .chain(ThemeKind::light_themes())
            .copied()
        {
            assert_eq!(
                AppSettings::parse_theme_kind(&theme_kind_to_string(kind)),
                Some(kind)
            );
        }
        assert_eq!(ThemeKind::dark_themes().len(), 16);
        assert_eq!(ThemeKind::light_themes().len(), 16);
        assert!(
            ThemeKind::dark_themes()
                .iter()
                .chain(ThemeKind::light_themes())
                .all(|kind| kind.label().split_whitespace().count() >= 2)
        );
    }

    #[test]
    fn every_curated_theme_drives_the_complete_ui() {
        let settings = AppSettings::default();
        for kind in ThemeKind::dark_themes()
            .iter()
            .chain(ThemeKind::light_themes())
            .copied()
        {
            let editor = kind.build();
            let ui = settings.ui_theme_for(kind);
            assert_eq!(ui.bg_primary, editor.bg_primary, "{}", kind.label());
            assert_eq!(ui.bg_secondary, editor.bg_secondary, "{}", kind.label());
            assert_eq!(ui.text_primary, editor.text_primary, "{}", kind.label());
        }
    }

    #[test]
    fn default_fonts_all_use_the_platform_monospace_family() {
        let settings = AppSettings::default();
        let expected = crate::platform::fonts::MONOSPACE;

        assert_eq!(settings.ui_font, expected);
        assert_eq!(settings.body_latin_font, expected);
        assert_eq!(settings.body_cjk_font, expected);
        assert_eq!(settings.code_font, expected);
    }

    #[test]
    fn defaults_enable_simple_mode_and_use_workspace_attachments_folder() {
        let settings = AppSettings::default();

        assert!(settings.simple_mode);
        assert_eq!(settings.minimap_position, MinimapPosition::Right);
        assert_eq!(settings.attachment_location, "workspace_folder");
        assert_eq!(settings.attachment_folder, "attachments");

        let missing_fields: AppSettings = serde_yaml::from_str("{}\n").expect("default settings");
        assert!(missing_fields.simple_mode);
        assert_eq!(missing_fields.minimap_position, MinimapPosition::Right);
        assert_eq!(missing_fields.attachment_location, "workspace_folder");
        assert_eq!(missing_fields.attachment_folder, "attachments");
        assert_eq!(missing_fields.link_syntax, "markdown");
        assert_eq!(missing_fields.link_path_style, "relative");
    }

    #[test]
    fn minimap_defaults_on_without_overriding_saved_opt_out() {
        let missing: AppSettings = serde_yaml::from_str("{}").unwrap();
        let disabled: AppSettings = serde_yaml::from_str("minimap_visible: false").unwrap();
        assert_eq!(
            AppSettings::default().minimap_position,
            MinimapPosition::Right
        );
        assert_eq!(missing.minimap_position, MinimapPosition::Right);
        assert_eq!(disabled.minimap_position, MinimapPosition::Off);
        let restored: AppSettings =
            serde_yaml::from_str(&serde_yaml::to_string(&disabled).unwrap()).unwrap();
        assert_eq!(restored.minimap_position, MinimapPosition::Off);
    }

    #[test]
    fn minimap_positions_roundtrip_and_migrate_legacy_boolean_settings() {
        for (value, expected) in [
            ("left", MinimapPosition::Left),
            ("right", MinimapPosition::Right),
            ("off", MinimapPosition::Off),
        ] {
            let settings: AppSettings =
                serde_yaml::from_str(&format!("minimap_position: {value}")).unwrap();
            assert_eq!(settings.minimap_position, expected);
            let yaml = serde_yaml::to_string(&settings).unwrap();
            assert!(!yaml.contains("minimap_visible"));
            assert!(yaml.contains(&format!("minimap_position: {value}")));
            assert_eq!(
                serde_yaml::from_str::<AppSettings>(&yaml).unwrap(),
                settings
            );
        }
        let legacy: AppSettings = serde_yaml::from_str("minimap_visible: true").unwrap();
        assert_eq!(legacy.minimap_position, MinimapPosition::Right);
        assert!(serde_yaml::from_str::<AppSettings>("minimap_position: invalid").is_err());
        assert!(serde_yaml::from_str::<AppSettings>("minimap_position: 1").is_err());
        assert!(
            serde_yaml::from_str::<AppSettings>("minimap_position: left\nminimap_visible: false")
                .is_err()
        );
        assert_eq!(
            MinimapPosition::ALL,
            [
                MinimapPosition::Left,
                MinimapPosition::Right,
                MinimapPosition::Off
            ]
        );
        assert!(MinimapPosition::Left.is_visible());
        assert!(MinimapPosition::Right.is_visible());
        assert!(!MinimapPosition::Off.is_visible());
    }

    #[test]
    fn removed_mermaid_settings_are_ignored_and_not_saved() {
        let settings: AppSettings =
            serde_yaml::from_str("mermaid_style: editorial\nmermaid_theme: mermaid-dark\n")
                .unwrap();
        let yaml = serde_yaml::to_string(&settings).unwrap();
        assert!(!yaml.contains("mermaid_style"));
        assert!(!yaml.contains("mermaid_theme"));
    }

    #[test]
    fn editor_body_font_size_is_one_point_smaller_than_the_legacy_setting() {
        let mut settings = AppSettings::default();
        assert_eq!(settings.font_size, 15.0);
        assert_eq!(settings.effective_editor_font_size(), 14.0);

        settings.font_size = 20.0;
        assert_eq!(settings.effective_editor_font_size(), 19.0);
    }

    #[test]
    fn editor_content_width_defaults_to_700() {
        let mut settings = AppSettings::default();
        assert_eq!(settings.editor_content_width, 700.0);
        assert_eq!(settings.effective_editor_content_width(), 700.0);

        settings.editor_content_width = 100.0;
        assert_eq!(settings.effective_editor_content_width(), 320.0);

        settings.editor_content_width = 2000.0;
        assert_eq!(settings.effective_editor_content_width(), 1600.0);
    }

    #[test]
    fn auto_save_defaults_to_disabled() {
        assert!(!AppSettings::default().auto_save);
    }

    #[test]
    fn terminal_cursor_shape_defaults_to_block_and_rejects_unknown_values() {
        let default_settings = AppSettings::default();
        assert_eq!(
            default_settings.terminal_cursor_shape(),
            TerminalCursorShape::Block
        );
        assert!(default_settings.terminal_copy_on_select);

        for shape in TerminalCursorShape::ALL {
            let settings = AppSettings {
                terminal_cursor_shape: shape.as_str().to_string(),
                ..AppSettings::default()
            };
            assert_eq!(settings.terminal_cursor_shape(), shape);
        }

        let invalid = AppSettings {
            terminal_cursor_shape: "unexpected".to_string(),
            ..AppSettings::default()
        };
        assert_eq!(invalid.terminal_cursor_shape(), TerminalCursorShape::Block);
    }

    #[test]
    fn terminal_launch_command_defaults_and_rejects_unknown_values() {
        let default_settings = AppSettings::default();
        assert_eq!(
            default_settings.terminal_launch_cli(),
            ChatAgentCli::Terminal
        );
        assert!(!default_settings.terminal_command_args.is_empty());

        for agent_cli in ChatAgentCli::all() {
            let settings = AppSettings {
                terminal_launch_command: agent_cli.settings_value().to_string(),
                ..AppSettings::default()
            };
            assert_eq!(settings.terminal_launch_cli(), agent_cli);
        }

        let invalid = AppSettings {
            terminal_launch_command: "unknown".to_string(),
            ..AppSettings::default()
        };
        assert_eq!(invalid.terminal_launch_cli(), ChatAgentCli::Terminal);
    }

    #[test]
    fn attachment_policy_respects_link_settings_and_preserves_defaults() {
        let policy = AppSettings::default().attachment_policy();

        assert_eq!(policy.link_syntax, AttachmentLinkSyntax::Markdown);
        assert_eq!(policy.path_style, AttachmentPathStyle::Relative);
        assert!(!policy.automatically_update_links);
        let wiki = AppSettings {
            link_syntax: "wikilink".into(),
            link_path_style: "shortest".into(),
            ..AppSettings::default()
        }
        .attachment_policy();
        assert_eq!(wiki.link_syntax, AttachmentLinkSyntax::WikiLink);
        assert_eq!(wiki.path_style, AttachmentPathStyle::Shortest);

        let external = AppSettings {
            attachment_location: "external_folder".into(),
            link_syntax: "wikilink".into(),
            link_path_style: "shortest".into(),
            ..AppSettings::default()
        };
        assert_eq!(
            external.attachment_policy().link_syntax,
            AttachmentLinkSyntax::Markdown
        );
        assert_eq!(
            external.workspace_link_policy().link_syntax,
            AttachmentLinkSyntax::WikiLink
        );
        assert_eq!(
            external.workspace_link_policy().path_style,
            AttachmentPathStyle::Shortest
        );
    }

    #[test]
    fn attachment_templates_preserve_legacy_literal_directories_and_roundtrip() {
        let workspace = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        let notes = workspace.path().join("notes");
        moeka_fs::local::native::create_dir(&notes).unwrap();
        let note = notes.join("document.md");
        for (location, base, folder) in [
            ("current_file", "current_file", ""),
            (
                "current_file_subfolder",
                "current_file",
                "assets/${fileName}",
            ),
            ("workspace_root", "workspace_root", ""),
            ("workspace_folder", "workspace_root", "assets/${fileName}"),
            ("external_folder", "external_folder", ""),
        ] {
            let yaml = format!(
                "attachment_location: {location}\nattachment_folder: 'assets/${{fileName}}'\n",
            );
            let mut settings: AppSettings = serde_yaml::from_str(&yaml).unwrap();
            settings.attachment_external_folder = external.path().to_str().unwrap().into();
            assert_eq!(settings.attachment_base_location(), base);
            assert_eq!(
                settings.effective_attachment_folder_template(),
                folder.replace('$', "$$"),
            );
            assert_eq!(settings.attachment_folder_template, None);
            let original = settings
                .attachment_policy()
                .target_directory(workspace.path(), &note)
                .unwrap();
            let serialized = serde_yaml::to_string(&settings).unwrap();
            assert!(!serialized.contains("attachment_folder_template"));
            let restored: AppSettings = serde_yaml::from_str(&serialized).unwrap();
            assert_eq!(restored, settings);

            settings.attachment_folder_template =
                Some(settings.effective_attachment_folder_template());
            settings.attachment_location = base.into();
            assert_eq!(
                settings
                    .attachment_policy()
                    .target_directory(workspace.path(), &note)
                    .unwrap(),
                original,
            );
            settings.attachment_folder_template = Some("photo/${folderName}/${fileName}".into());
            let restored: AppSettings =
                serde_yaml::from_str(&serde_yaml::to_string(&settings).unwrap()).unwrap();
            assert_eq!(restored, settings);
            let expected_base = match base {
                "current_file" => notes.as_path(),
                "external_folder" => external.path(),
                _ => workspace.path(),
            };
            assert_eq!(
                restored
                    .attachment_policy()
                    .target_directory(workspace.path(), &note)
                    .unwrap(),
                expected_base.join("photo/notes/document"),
            );
        }
    }

    #[test]
    fn editor_theme_mode_defaults_to_colorful() {
        assert_eq!(
            AppSettings::default().editor_theme_mode(),
            EditorThemeMode::Colorful
        );
        assert_eq!(
            AppSettings::default().dark_editor_theme_mode(),
            EditorThemeMode::Colorful
        );
        assert_eq!(
            AppSettings::default().light_editor_theme_mode(),
            EditorThemeMode::Colorful
        );
    }

    #[test]
    fn invalid_editor_theme_mode_falls_back_to_colorful() {
        let settings = AppSettings {
            editor_theme_mode: "unexpected".to_string(),
            ..AppSettings::default()
        };

        assert_eq!(settings.editor_theme_mode(), EditorThemeMode::Colorful);
    }

    #[test]
    fn appearance_specific_editor_theme_mode_uses_matching_slot() {
        let settings = AppSettings {
            theme: "One Dark".to_string(),
            dark_editor_theme_mode: "monochrome".to_string(),
            light_editor_theme_mode: "colorful".to_string(),
            ..AppSettings::default()
        };

        assert_eq!(
            settings.editor_theme_mode_for_appearance(true),
            EditorThemeMode::Monochrome
        );
        assert_eq!(
            settings.editor_theme_mode_for_appearance(false),
            EditorThemeMode::Colorful
        );
    }
}
