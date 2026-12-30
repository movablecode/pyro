pub const MENU_BAR_HEIGHT: f32 = 28.0;
pub const TAB_BAR_HEIGHT: f32 = 36.0;
pub const COLLAPSED_BTN_X: f32 = 6.0;
pub const COLLAPSED_BTN_W: f32 = 32.0;
pub const COLLAPSED_ROOT_W: f32 = 132.0;
pub const DROPDOWN_WIDTH: f32 = 280.0;
pub const DROPDOWN_ITEM_HEIGHT: f32 = 26.0;

#[inline]
pub fn tab_bar_top(show_menu_bar: bool) -> f32 {
    if show_menu_bar {
        MENU_BAR_HEIGHT
    } else {
        0.0
    }
}

#[inline]
pub fn tab_start_x(show_menu_bar: bool) -> f32 {
    if show_menu_bar {
        8.0
    } else {
        COLLAPSED_BTN_X + COLLAPSED_BTN_W + 6.0
    }
}

#[inline]
pub fn editor_top(show_menu_bar: bool) -> f32 {
    tab_bar_top(show_menu_bar) + TAB_BAR_HEIGHT + 8.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    NewTab,
    CloseTab,
    Open,
    Save,
    SaveAs,
    SaveAll,
    Quit,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    Find,
    Replace,
    GotoLine,
    SplitIntoLines,
    AddCursorUp,
    AddCursorDown,
    ExpandToLine,
    ExpandToWord,
    ExpandToBrackets,
    SingleSelection,
    AddFolderToProject,
    OpenProject,
    SaveProjectAs,
    ToggleSidebar,
    OpenSettings,
    OpenKeyBindings,
    SelectColorScheme,
    SelectUiTheme,
    CommandPalette,
    DocumentStats,
    ToggleMenuBar,
    OpenFileTui,
    OpenConsole,
    SshTerminals,
    SshQuickConnect,
    FtpSftp,
    PluginsSubmenu,
    PackageRefreshIndex,
    PackageUpdatePlugins,
    PackageUpdateAllPlugins,
    CheckUpdates,
    About,
}

pub struct MenuItem {
    pub label: &'static str,
    pub action: MenuAction,
}

pub struct TopMenu {
    pub title: &'static str,
    pub x: f32,
    pub w: f32,
    pub items: &'static [MenuItem],
}

pub const TOP_MENUS: &[TopMenu] = &[
    TopMenu {
        title: "File",
        x: 8.0,
        w: 52.0,
        items: &[
            MenuItem { label: "New Tab     Ctrl+N", action: MenuAction::NewTab },
            MenuItem { label: "Close Tab   Ctrl+W", action: MenuAction::CloseTab },
            MenuItem { label: "Open...     Ctrl+O", action: MenuAction::Open },
            MenuItem { label: "Save        Ctrl+S", action: MenuAction::Save },
            MenuItem { label: "Save As...", action: MenuAction::SaveAs },
            MenuItem { label: "Save All", action: MenuAction::SaveAll },
            MenuItem { label: "Quit", action: MenuAction::Quit },
        ],
    },
    TopMenu {
        title: "Edit",
        x: 64.0,
        w: 52.0,
        items: &[
            MenuItem { label: "Undo        Ctrl+Z", action: MenuAction::Undo },
            MenuItem { label: "Redo        Ctrl+Y", action: MenuAction::Redo },
            MenuItem { label: "Cut         Ctrl+X", action: MenuAction::Cut },
            MenuItem { label: "Copy        Ctrl+C", action: MenuAction::Copy },
            MenuItem { label: "Paste       Ctrl+V", action: MenuAction::Paste },
            MenuItem { label: "Select All  Ctrl+A", action: MenuAction::SelectAll },
            MenuItem { label: "Find...     Ctrl+F", action: MenuAction::Find },
            MenuItem { label: "Replace...  Ctrl+H", action: MenuAction::Replace },
            MenuItem { label: "Go to Line  Ctrl+G", action: MenuAction::GotoLine },
        ],
    },
    TopMenu {
        title: "Selection",
        x: 120.0,
        w: 84.0,
        items: &[
            MenuItem { label: "Split into Lines  Ctrl+Shift+L", action: MenuAction::SplitIntoLines },
            MenuItem { label: "Add Previous Line Alt+Shift+Up", action: MenuAction::AddCursorUp },
            MenuItem { label: "Add Next Line     Alt+Shift+Dn", action: MenuAction::AddCursorDown },
            MenuItem { label: "Expand to Line    Ctrl+L", action: MenuAction::ExpandToLine },
            MenuItem { label: "Expand to Word    Ctrl+D", action: MenuAction::ExpandToWord },
            MenuItem { label: "Expand to Bracket Ctrl+Shift+M", action: MenuAction::ExpandToBrackets },
            MenuItem { label: "Single Selection  Esc", action: MenuAction::SingleSelection },
        ],
    },
    TopMenu {
        title: "Project",
        x: 208.0,
        w: 72.0,
        items: &[
            MenuItem { label: "Add Folder...", action: MenuAction::AddFolderToProject },
            MenuItem { label: "Open Project...", action: MenuAction::OpenProject },
            MenuItem { label: "Save Project As...", action: MenuAction::SaveProjectAs },
            MenuItem { label: "Toggle Sidebar Ctrl+B", action: MenuAction::ToggleSidebar },
        ],
    },
    TopMenu {
        title: "Config",
        x: 284.0,
        w: 66.0,
        items: &[
            MenuItem { label: "Settings...", action: MenuAction::OpenSettings },
            MenuItem { label: "Key Bindings...", action: MenuAction::OpenKeyBindings },
            MenuItem { label: "Color Scheme...", action: MenuAction::SelectColorScheme },
            MenuItem { label: "UI Theme...", action: MenuAction::SelectUiTheme },
        ],
    },
    TopMenu {
        title: "Tools",
        x: 354.0,
        w: 56.0,
        items: &[
            MenuItem { label: "Open File TUI   Ctrl+Shift+O", action: MenuAction::OpenFileTui },
            MenuItem { label: "Console         Ctrl+Shift+C", action: MenuAction::OpenConsole },
            MenuItem { label: "SSH Terminals   Ctrl+Alt+T", action: MenuAction::SshTerminals },
            MenuItem { label: "SSH Quick Conn...", action: MenuAction::SshQuickConnect },
            MenuItem { label: "FTP / SFTP...", action: MenuAction::FtpSftp },
            MenuItem { label: "Plugins          ▸", action: MenuAction::PluginsSubmenu },
            MenuItem { label: "Plugin: Refresh Index", action: MenuAction::PackageRefreshIndex },
            MenuItem { label: "Plugin: Update", action: MenuAction::PackageUpdatePlugins },
            MenuItem { label: "Plugin: Update All", action: MenuAction::PackageUpdateAllPlugins },
        ],
    },
    TopMenu {
        title: "Help",
        x: 414.0,
        w: 54.0,
        items: &[
            MenuItem { label: "Command Palette...", action: MenuAction::CommandPalette },
            MenuItem { label: "Document Statistics", action: MenuAction::DocumentStats },
            MenuItem { label: "Toggle Menu Bar", action: MenuAction::ToggleMenuBar },
            MenuItem { label: "Check for Updates...", action: MenuAction::CheckUpdates },
            MenuItem { label: "About pyro", action: MenuAction::About },
        ],
    },
];

pub fn hit_top_menu(show_menu_bar: bool, x: f32, y: f32) -> Option<usize> {
    if !show_menu_bar || y < 0.0 || y > MENU_BAR_HEIGHT {
        return None;
    }
    TOP_MENUS.iter().position(|m| x >= m.x && x <= m.x + m.w)
}

pub fn hit_collapsed_menu_btn(show_menu_bar: bool, x: f32, y: f32) -> bool {
    if show_menu_bar {
        return false;
    }
    x >= COLLAPSED_BTN_X
        && x <= COLLAPSED_BTN_X + COLLAPSED_BTN_W
        && y >= 4.0
        && y <= TAB_BAR_HEIGHT - 4.0
}

pub fn hit_collapsed_root_item(x: f32, y: f32) -> Option<usize> {
    let rx = COLLAPSED_BTN_X;
    let ry = TAB_BAR_HEIGHT;
    let total_h = TOP_MENUS.len() as f32 * DROPDOWN_ITEM_HEIGHT;
    if x >= rx && x <= rx + COLLAPSED_ROOT_W && y >= ry && y <= ry + total_h {
        let idx = ((y - ry) / DROPDOWN_ITEM_HEIGHT) as usize;
        if idx < TOP_MENUS.len() {
            return Some(idx);
        }
    }
    None
}

pub fn dropdown_origin(open_menu: usize, show_menu_bar: bool) -> (f32, f32) {
    if show_menu_bar {
        let dx = TOP_MENUS.get(open_menu).map(|m| m.x).unwrap_or(8.0);
        (dx, MENU_BAR_HEIGHT)
    } else {
        (
            COLLAPSED_BTN_X + COLLAPSED_ROOT_W + 2.0,
            TAB_BAR_HEIGHT + (open_menu as f32 * DROPDOWN_ITEM_HEIGHT),
        )
    }
}

pub fn hit_dropdown_item(open_menu: usize, show_menu_bar: bool, x: f32, y: f32) -> Option<usize> {
    let menu = TOP_MENUS.get(open_menu)?;
    let (dx, dy) = dropdown_origin(open_menu, show_menu_bar);
    let total_h = menu.items.len() as f32 * DROPDOWN_ITEM_HEIGHT;
    if x >= dx && x <= dx + DROPDOWN_WIDTH && y >= dy && y <= dy + total_h {
        let idx = ((y - dy) / DROPDOWN_ITEM_HEIGHT) as usize;
        if idx < menu.items.len() {
            return Some(idx);
        }
    }
    None
}

pub const SUBMENU_WIDTH: f32 = 220.0;

pub fn plugins_submenu_index(open_menu: usize) -> Option<usize> {
    TOP_MENUS
        .get(open_menu)?
        .items
        .iter()
        .position(|it| it.action == MenuAction::PluginsSubmenu)
}

pub fn submenu_origin(open_menu: usize, parent_item_idx: usize, show_menu_bar: bool) -> (f32, f32) {
    let (dx, dy) = dropdown_origin(open_menu, show_menu_bar);
    (
        dx + DROPDOWN_WIDTH + 2.0,
        dy + parent_item_idx as f32 * DROPDOWN_ITEM_HEIGHT,
    )
}

pub fn hit_submenu_item(
    open_menu: usize,
    parent_item_idx: usize,
    show_menu_bar: bool,
    item_count: usize,
    x: f32,
    y: f32,
) -> Option<usize> {
    if item_count == 0 {
        return None;
    }
    let (sx, sy) = submenu_origin(open_menu, parent_item_idx, show_menu_bar);
    let total_h = item_count as f32 * DROPDOWN_ITEM_HEIGHT;
    if x >= sx && x <= sx + SUBMENU_WIDTH && y >= sy && y <= sy + total_h {
        let idx = ((y - sy) / DROPDOWN_ITEM_HEIGHT) as usize;
        if idx < item_count {
            return Some(idx);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_plugins_submenu_geometry_and_hit() {
        let tools_idx = TOP_MENUS.iter().position(|m| m.title == "Tools").unwrap();
        let parent_idx = plugins_submenu_index(tools_idx).expect("Tools must contain Plugins submenu");
        assert_eq!(TOP_MENUS[tools_idx].items[parent_idx].action, MenuAction::PluginsSubmenu);
        assert_eq!(plugins_submenu_index(0), None);

        let (dx, dy) = dropdown_origin(tools_idx, true);
        let (sx, sy) = submenu_origin(tools_idx, parent_idx, true);
        assert!(sx > dx + DROPDOWN_WIDTH);
        assert_eq!(sy, dy + parent_idx as f32 * DROPDOWN_ITEM_HEIGHT);

        assert_eq!(hit_submenu_item(tools_idx, parent_idx, true, 0, sx + 5.0, sy + 5.0), None);
        assert_eq!(hit_submenu_item(tools_idx, parent_idx, true, 3, sx + 5.0, sy + 5.0), Some(0));
        assert_eq!(
            hit_submenu_item(tools_idx, parent_idx, true, 3, sx + 5.0, sy + DROPDOWN_ITEM_HEIGHT + 5.0),
            Some(1)
        );
        assert_eq!(
            hit_submenu_item(tools_idx, parent_idx, true, 3, sx + 5.0, sy + 3.0 * DROPDOWN_ITEM_HEIGHT + 5.0),
            None
        );
        assert_eq!(hit_submenu_item(tools_idx, parent_idx, true, 3, sx - 10.0, sy + 5.0), None);
    }
}
