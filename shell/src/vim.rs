use crate::deps::*;

const MAX_COUNT_DIGITS: usize = 4;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub super_: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyInput {
    pub unicode: Option<char>,
    pub is_escape: bool,
    pub mods: Modifiers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDir {
    Down,
    Up,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageTarget {
    First,
    Last,
    Number(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotToolKind {
    Pencil,
    Highlighter,
    Eraser,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkupKind {
    Highlight,
    Underline,
    Strikethrough,
    Squiggly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizingChoice {
    FitWidth,
    FitPage,
    Automatic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VimCommand {
    Scroll(ScrollDir, u32),
    ScrollHalfPage { down: bool, count: u32 },
    StepPage { next: bool, count: u32 },
    GotoPage(PageTarget),
    HistoryBack,
    HistoryForward,
    Find,
    FindNext,
    FindPrev,
    Copy,
    NextTab(Option<u32>),
    PrevTab(u32),
    ToggleEditMode,
    SelectTool(AnnotToolKind),
    HighlightOrHighlighter,
    UnderlineOrUndo,
    Redo,
    AddStickyNote,
    MarkupSelection(MarkupKind),
    StepToolSize { larger: bool },
    CycleToolColor,
    ToggleEraserMode,
    SetSizing(SizingChoice),
    ZoomIn,
    ZoomOut,
    ResetZoom,
    ToggleContinuous,
    ToggleDualPage,
    ToggleOddLeft,
    Rotate { clockwise: bool },
    ShowShortcuts,
    Escape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VimOutcome {
    Handled(VimCommand),
    Pending,
    Cleared,
    Ignored,
}

#[derive(Debug, Default)]
pub struct VimState {
    count: String,
    pending_g: bool,
}

impl VimState {
    pub fn has_pending(&self) -> bool {
        self.pending_g || !self.count.is_empty()
    }

    pub fn pending_display(&self) -> String {
        let mut s = self.count.clone();
        if self.pending_g {
            s.push('g');
        }
        s
    }

    pub fn clear(&mut self) {
        self.count.clear();
        self.pending_g = false;
    }

    fn take_count(&mut self) -> Option<u32> {
        let parsed = self.count.parse::<u32>().ok().filter(|&n| n > 0);
        self.clear();
        parsed
    }

    pub fn handle_key(&mut self, input: KeyInput) -> VimOutcome {
        if input.mods.alt || input.mods.super_ {
            return VimOutcome::Ignored;
        }

        if input.is_escape {
            if self.has_pending() {
                self.clear();
                return VimOutcome::Cleared;
            }
            return VimOutcome::Handled(VimCommand::Escape);
        }

        if input.mods.ctrl {
            if input.mods.shift {
                return VimOutcome::Ignored;
            }
            return match input.unicode.map(|c| c.to_ascii_lowercase()) {
                Some('d') => {
                    let count = self.take_count().unwrap_or(1);
                    VimOutcome::Handled(VimCommand::ScrollHalfPage { down: true, count })
                }
                Some('u') => {
                    let count = self.take_count().unwrap_or(1);
                    VimOutcome::Handled(VimCommand::ScrollHalfPage { down: false, count })
                }
                Some('r') => {
                    self.clear();
                    VimOutcome::Handled(VimCommand::Redo)
                }
                _ => VimOutcome::Ignored,
            };
        }

        let Some(ch) = input.unicode else {
            return VimOutcome::Ignored;
        };

        if self.pending_g {
            let count = self.take_count();
            return match ch {
                'g' => {
                    let target = count.map_or(PageTarget::First, PageTarget::Number);
                    VimOutcome::Handled(VimCommand::GotoPage(target))
                }
                't' => VimOutcome::Handled(VimCommand::NextTab(count)),
                'T' => VimOutcome::Handled(VimCommand::PrevTab(count.unwrap_or(1))),
                _ => VimOutcome::Cleared,
            };
        }

        if ch.is_ascii_digit() {
            if ch == '0' && self.count.is_empty() {
                return VimOutcome::Handled(VimCommand::ResetZoom);
            }
            if self.count.len() < MAX_COUNT_DIGITS {
                self.count.push(ch);
            }
            return VimOutcome::Pending;
        }

        if ch == 'g' {
            self.pending_g = true;
            return VimOutcome::Pending;
        }

        let count = self.take_count();
        let repeat = count.unwrap_or(1);

        let cmd = match ch {
            'j' => VimCommand::Scroll(ScrollDir::Down, repeat),
            'k' => VimCommand::Scroll(ScrollDir::Up, repeat),
            'h' => VimCommand::Scroll(ScrollDir::Left, repeat),
            'l' => VimCommand::Scroll(ScrollDir::Right, repeat),
            'J' => VimCommand::StepPage {
                next: true,
                count: repeat,
            },
            'K' => VimCommand::StepPage {
                next: false,
                count: repeat,
            },
            'G' => {
                let target = count.map_or(PageTarget::Last, PageTarget::Number);
                VimCommand::GotoPage(target)
            }
            'H' => VimCommand::HistoryBack,
            'L' => VimCommand::HistoryForward,
            '/' => VimCommand::Find,
            'n' => VimCommand::FindNext,
            'N' => VimCommand::FindPrev,
            'y' => VimCommand::Copy,

            // Annotations & tools
            'e' => VimCommand::ToggleEditMode,
            'p' => VimCommand::SelectTool(AnnotToolKind::Pencil),
            't' => VimCommand::SelectTool(AnnotToolKind::Text),
            'x' => VimCommand::SelectTool(AnnotToolKind::Eraser),
            'm' => VimCommand::HighlightOrHighlighter,
            'u' => VimCommand::UnderlineOrUndo,
            's' => VimCommand::AddStickyNote,
            'S' => VimCommand::MarkupSelection(MarkupKind::Strikethrough),
            '~' => VimCommand::MarkupSelection(MarkupKind::Squiggly),
            '[' => VimCommand::StepToolSize { larger: false },
            ']' => VimCommand::StepToolSize { larger: true },
            'C' => VimCommand::CycleToolColor,
            'E' => VimCommand::ToggleEraserMode,

            // View & zoom
            'w' => VimCommand::SetSizing(SizingChoice::FitWidth),
            'f' => VimCommand::SetSizing(SizingChoice::FitPage),
            'a' => VimCommand::SetSizing(SizingChoice::Automatic),
            '+' | '=' => VimCommand::ZoomIn,
            '-' => VimCommand::ZoomOut,
            'c' => VimCommand::ToggleContinuous,
            'd' => VimCommand::ToggleDualPage,
            'o' => VimCommand::ToggleOddLeft,
            'r' => VimCommand::Rotate { clockwise: true },
            'R' => VimCommand::Rotate { clockwise: false },
            '?' => VimCommand::ShowShortcuts,
            _ => return VimOutcome::Ignored,
        };

        VimOutcome::Handled(cmd)
    }
}

pub fn key_input_from_gdk(keyval: gdk::Key, state: gdk::ModifierType) -> KeyInput {
    let mods = Modifiers {
        ctrl: state.contains(gdk::ModifierType::CONTROL_MASK),
        shift: state.contains(gdk::ModifierType::SHIFT_MASK),
        alt: state.contains(gdk::ModifierType::ALT_MASK),
        super_: state.contains(gdk::ModifierType::SUPER_MASK)
            || state.contains(gdk::ModifierType::META_MASK),
    };

    let is_escape = keyval == gdk::Key::Escape;
    let unicode = match keyval {
        gdk::Key::KP_Add => Some('+'),
        gdk::Key::KP_Subtract => Some('-'),
        gdk::Key::KP_Divide => Some('/'),
        _ => keyval.to_unicode().filter(|c| !c.is_control()),
    };

    KeyInput {
        unicode,
        is_escape,
        mods,
    }
}

/// Returns true when keyboard focus is inside a text input, popover, or dialog
/// where typing must reach the focused widget instead of Vim commands.
pub fn should_bypass_vim(focus: Option<&gtk::Widget>) -> bool {
    let mut current = focus.cloned();
    while let Some(widget) = current {
        if widget.is::<gtk::Editable>()
            || widget.is::<gtk::Text>()
            || widget.is::<gtk::TextView>()
            || widget.is::<gtk::SpinButton>()
            || widget.is::<gtk::Popover>()
            || widget.is::<adw::Dialog>()
        {
            return true;
        }
        current = widget.parent();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(ch: char) -> KeyInput {
        KeyInput {
            unicode: Some(ch),
            is_escape: false,
            mods: Modifiers::default(),
        }
    }

    fn ctrl(ch: char) -> KeyInput {
        KeyInput {
            unicode: Some(ch),
            is_escape: false,
            mods: Modifiers {
                ctrl: true,
                ..Default::default()
            },
        }
    }

    fn esc() -> KeyInput {
        KeyInput {
            unicode: None,
            is_escape: true,
            mods: Modifiers::default(),
        }
    }

    #[test]
    fn counted_navigation_and_page_jumps() {
        let mut s = VimState::default();
        assert_eq!(s.handle_key(key('5')), VimOutcome::Pending);
        assert_eq!(s.pending_display(), "5");
        assert_eq!(
            s.handle_key(key('j')),
            VimOutcome::Handled(VimCommand::Scroll(ScrollDir::Down, 5))
        );
        assert!(!s.has_pending());

        assert_eq!(s.handle_key(key('g')), VimOutcome::Pending);
        assert_eq!(s.pending_display(), "g");
        assert_eq!(
            s.handle_key(key('g')),
            VimOutcome::Handled(VimCommand::GotoPage(PageTarget::First))
        );

        assert_eq!(s.handle_key(key('1')), VimOutcome::Pending);
        assert_eq!(s.handle_key(key('2')), VimOutcome::Pending);
        assert_eq!(s.pending_display(), "12");
        assert_eq!(
            s.handle_key(key('G')),
            VimOutcome::Handled(VimCommand::GotoPage(PageTarget::Number(12)))
        );

        assert_eq!(s.handle_key(key('3')), VimOutcome::Pending);
        assert_eq!(s.handle_key(key('g')), VimOutcome::Pending);
        assert_eq!(s.pending_display(), "3g");
        assert_eq!(
            s.handle_key(key('g')),
            VimOutcome::Handled(VimCommand::GotoPage(PageTarget::Number(3)))
        );
    }

    #[test]
    fn tab_and_zero_reset_zoom_behavior() {
        let mut s = VimState::default();
        assert_eq!(s.handle_key(key('0')), VimOutcome::Handled(VimCommand::ResetZoom));

        assert_eq!(s.handle_key(key('1')), VimOutcome::Pending);
        assert_eq!(s.handle_key(key('0')), VimOutcome::Pending);
        assert_eq!(s.pending_display(), "10");
        assert_eq!(
            s.handle_key(key('J')),
            VimOutcome::Handled(VimCommand::StepPage {
                next: true,
                count: 10
            })
        );

        assert_eq!(s.handle_key(key('g')), VimOutcome::Pending);
        assert_eq!(s.handle_key(key('t')), VimOutcome::Handled(VimCommand::NextTab(None)));

        assert_eq!(s.handle_key(key('2')), VimOutcome::Pending);
        assert_eq!(s.handle_key(key('g')), VimOutcome::Pending);
        assert_eq!(
            s.handle_key(key('t')),
            VimOutcome::Handled(VimCommand::NextTab(Some(2)))
        );

        assert_eq!(s.handle_key(key('g')), VimOutcome::Pending);
        assert_eq!(s.handle_key(key('T')), VimOutcome::Handled(VimCommand::PrevTab(1)));
    }

    #[test]
    fn annotation_tools_and_ctrl_shortcuts() {
        let mut s = VimState::default();
        assert_eq!(s.handle_key(key('e')), VimOutcome::Handled(VimCommand::ToggleEditMode));
        assert_eq!(
            s.handle_key(key('p')),
            VimOutcome::Handled(VimCommand::SelectTool(AnnotToolKind::Pencil))
        );
        assert_eq!(
            s.handle_key(key('t')),
            VimOutcome::Handled(VimCommand::SelectTool(AnnotToolKind::Text))
        );
        assert_eq!(
            s.handle_key(key('m')),
            VimOutcome::Handled(VimCommand::HighlightOrHighlighter)
        );
        assert_eq!(
            s.handle_key(key('x')),
            VimOutcome::Handled(VimCommand::SelectTool(AnnotToolKind::Eraser))
        );
        assert_eq!(s.handle_key(key('u')), VimOutcome::Handled(VimCommand::UnderlineOrUndo));
        assert_eq!(s.handle_key(ctrl('r')), VimOutcome::Handled(VimCommand::Redo));
        assert_eq!(
            s.handle_key(ctrl('d')),
            VimOutcome::Handled(VimCommand::ScrollHalfPage {
                down: true,
                count: 1
            })
        );
        assert_eq!(s.handle_key(key('[')), VimOutcome::Handled(VimCommand::StepToolSize { larger: false }));
        assert_eq!(s.handle_key(key(']')), VimOutcome::Handled(VimCommand::StepToolSize { larger: true }));
        assert_eq!(s.handle_key(key('C')), VimOutcome::Handled(VimCommand::CycleToolColor));
        assert_eq!(s.handle_key(key('E')), VimOutcome::Handled(VimCommand::ToggleEraserMode));

        // Escape clears pending first, then forwards Escape
        assert_eq!(s.handle_key(key('4')), VimOutcome::Pending);
        assert_eq!(s.handle_key(esc()), VimOutcome::Cleared);
        assert!(!s.has_pending());
        assert_eq!(s.handle_key(esc()), VimOutcome::Handled(VimCommand::Escape));
    }

    #[test]
    fn preserves_wm_and_app_modifier_keys() {
        let mut s = VimState::default();
        let super_j = KeyInput {
            unicode: Some('j'),
            is_escape: false,
            mods: Modifiers {
                super_: true,
                ..Default::default()
            },
        };
        assert_eq!(s.handle_key(super_j), VimOutcome::Ignored);

        let alt_1 = KeyInput {
            unicode: Some('1'),
            is_escape: false,
            mods: Modifiers {
                alt: true,
                ..Default::default()
            },
        };
        assert_eq!(s.handle_key(alt_1), VimOutcome::Ignored);
        assert_eq!(s.handle_key(ctrl('t')), VimOutcome::Ignored);
        assert_eq!(s.handle_key(ctrl('w')), VimOutcome::Ignored);
    }
}

