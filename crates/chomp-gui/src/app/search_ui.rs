//! Editing the search box: the caret, the selection, the clipboard and the
//! mouse.

use super::*;

/// The text being edited. The selection goes from `anchor` to `caret`, both
/// byte offsets.
pub(super) struct Line<'a> {
    pub(super) text: &'a mut String,
    pub(super) caret: usize,
    pub(super) anchor: Option<usize>,
}

/// What a key did.
#[derive(Default, Debug, PartialEq)]
pub(super) struct Done {
    /// The key was the box's, whether or not anything moved.
    pub(super) used: bool,
    pub(super) changed: bool,
    /// Text for the clipboard.
    pub(super) copy: Option<String>,
}

impl Line<'_> {
    pub(super) fn selection(&self) -> std::ops::Range<usize> {
        let a = self.anchor.unwrap_or(self.caret);
        a.min(self.caret)..a.max(self.caret)
    }

    fn move_to(&mut self, to: usize, extend: bool) {
        self.anchor = extend.then(|| self.anchor.unwrap_or(self.caret)).filter(|&a| a != to);
        self.caret = to;
    }

    /// Puts `new` where the selection is, or at the caret.
    fn replace(&mut self, range: std::ops::Range<usize>, new: &str) -> bool {
        let changed = !range.is_empty() || !new.is_empty();
        self.caret = range.start + new.len();
        self.text.replace_range(range, new);
        self.anchor = None;
        changed
    }

    pub(super) fn key(&mut self, key: &str, ctrl: bool, shift: bool, typed: Option<&str>, paste: impl FnOnce() -> Option<String>) -> Done {
        let (at, selected) = (self.caret, self.selection());
        // A letter away, or a word with ctrl.
        let left = if ctrl { word_start(self.text, at) } else { self.text[..at].chars().next_back().map_or(at, |c| at - c.len_utf8()) };
        let right = if ctrl { word_end(self.text, at) } else { self.text[at..].chars().next().map_or(at, |c| at + c.len_utf8()) };
        let mut done = Done { used: true, ..Done::default() };
        match key {
            // Without shift, an arrow drops the selection at that end of it.
            "left" => self.move_to(if !shift && !selected.is_empty() { selected.start } else { left }, shift),
            "right" => self.move_to(if !shift && !selected.is_empty() { selected.end } else { right }, shift),
            "home" => self.move_to(0, shift),
            "end" => self.move_to(self.text.len(), shift),
            "backspace" => done.changed = self.replace(if selected.is_empty() { left..at } else { selected }, ""),
            "delete" => done.changed = self.replace(if selected.is_empty() { at..right } else { selected }, ""),
            "a" if ctrl => {
                self.caret = self.text.len();
                self.anchor = (!self.text.is_empty()).then_some(0);
            }
            "c" | "x" if ctrl => {
                if !selected.is_empty() {
                    done.copy = Some(self.text[selected.clone()].to_string());
                    if key == "x" {
                        done.changed = self.replace(selected, "");
                    }
                }
            }
            "v" if ctrl => {
                if let Some(new) = paste() {
                    // One line: breaks and tabs become spaces.
                    let new: String = new.trim_end_matches(['\r', '\n']).replace("\r\n", " ").chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
                    if !new.is_empty() {
                        done.changed = self.replace(selected, &new);
                    }
                }
            }
            _ if ctrl => done.used = false,
            // Not every keyboard path gives the space a key_char.
            "space" => done.changed = self.replace(if selected.is_empty() { at..at } else { selected }, " "),
            "enter" | "escape" | "tab" | "up" | "down" | "pageup" | "pagedown" => done.used = false,
            _ => match typed {
                Some(c) if !c.chars().any(char::is_control) => done.changed = self.replace(if selected.is_empty() { at..at } else { selected }, c),
                _ => done.used = false,
            },
        }
        done
    }
}

impl Chomp {
    /// Where the search's caret is: a byte offset, the end unless moved.
    pub(super) fn caret(&self) -> usize {
        self.caret.filter(|&c| self.query.is_char_boundary(c)).unwrap_or(self.query.len())
    }

    /// The selected part of the query, empty when nothing is.
    pub(super) fn search_selection(&self) -> std::ops::Range<usize> {
        let at = self.caret();
        let a = self.anchor.filter(|&a| self.query.is_char_boundary(a)).unwrap_or(at);
        a.min(at)..a.max(at)
    }

    fn set_selection(&mut self, caret: usize, anchor: Option<usize>) {
        // At the end the caret stays there when the query changes elsewhere.
        self.caret = (caret < self.query.len()).then_some(caret);
        self.anchor = anchor.filter(|&a| a != caret);
    }

    pub(super) fn on_search_key(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        if k.modifiers.alt || k.modifiers.platform {
            return;
        }
        let (caret, anchor) = (self.caret(), self.anchor.filter(|&a| self.query.is_char_boundary(a)));
        let mut line = Line { text: &mut self.query, caret, anchor };
        let done = line.key(&k.key, k.modifiers.control, k.modifiers.shift, k.key_char.as_deref(), || cx.read_from_clipboard().and_then(|i| i.text()));
        if !done.used {
            return;
        }
        let (caret, anchor) = (line.caret, line.anchor);
        self.set_selection(caret, anchor);
        if let Some(text) = done.copy {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        }
        cx.stop_propagation();
        cx.notify();
        if done.changed {
            self.refilter();
        }
    }

    /// The offset between letters nearest to the pointer.
    fn search_offset(&self, pointer: gpui::Point<Pixels>) -> Option<usize> {
        let layout = self.search_layout.borrow().clone()?;
        let origin = layout.position_for_index(0)?;
        // Only across counts: a drag may wander above or below the box.
        let at = point(pointer.x, origin.y + px(1.));
        let (Ok(i) | Err(i)) = layout.index_for_position(at);
        let mut i = i.min(self.query.len());
        while !self.query.is_char_boundary(i) {
            i -= 1;
        }
        let Some(c) = self.query[i..].chars().next() else { return Some(i) };
        let next = i + c.len_utf8();
        match (layout.position_for_index(i), layout.position_for_index(next)) {
            (Some(a), Some(b)) if pointer.x - a.x > b.x - pointer.x => Some(next),
            _ => Some(i),
        }
    }

    /// A press in the box: places the caret, or selects a word or everything.
    pub(super) fn search_mouse_down(&mut self, e: &gpui::MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let was_focused = self.search_focus.is_focused(window);
        window.focus(&self.search_focus, cx);
        if let Some(at) = self.search_offset(e.position) {
            match e.click_count {
                1 => {
                    let anchor = (e.modifiers.shift && was_focused).then(|| self.anchor.unwrap_or(self.caret()));
                    self.set_selection(at, anchor);
                    self.drag = Some(Drag::Search);
                }
                2 => {
                    let start = self.query[..at].rfind(' ').map_or(0, |i| i + 1);
                    let end = self.query[at..].find(' ').map_or(self.query.len(), |i| at + i);
                    self.set_selection(end, Some(start));
                }
                _ => self.set_selection(self.query.len(), Some(0)),
            }
        }
        cx.notify();
    }

    pub(super) fn search_drag(&mut self, pointer: gpui::Point<Pixels>) {
        if let Some(at) = self.search_offset(pointer) {
            let anchor = self.anchor.unwrap_or(self.caret());
            self.set_selection(at, Some(anchor));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Done, Line};

    fn press(line: &mut Line, key: &str, ctrl: bool, shift: bool) -> Done {
        line.key(key, ctrl, shift, (key.len() == 1 && !ctrl).then_some(key), || Some("two\r\nlines\n".into()))
    }

    #[test]
    fn edits_with_a_selection() {
        let mut text = String::from("ped água");
        let mut line = Line { caret: text.len(), anchor: None, text: &mut text };
        press(&mut line, "left", true, true);
        assert_eq!(line.selection(), 4..9);
        assert_eq!(press(&mut line, "c", true, false), Done { used: true, changed: false, copy: Some("água".into()) });
        // Typing replaces what is selected.
        assert!(press(&mut line, "x", false, false).changed);
        assert_eq!((line.text.as_str(), line.caret, line.anchor), ("ped x", 5, None));
        press(&mut line, "a", true, false);
        assert_eq!(press(&mut line, "x", true, false).copy.as_deref(), Some("ped x"));
        assert_eq!((line.text.as_str(), line.caret), ("", 0));
        // A paste stays on one line.
        assert!(press(&mut line, "v", true, false).changed);
        assert_eq!(line.text.as_str(), "two lines");
        // An arrow without shift drops the selection at its end.
        press(&mut line, "a", true, false);
        press(&mut line, "left", false, false);
        assert_eq!((line.caret, line.anchor), (0, None));
        press(&mut line, "right", false, true);
        press(&mut line, "delete", false, false);
        assert_eq!(line.text.as_str(), "wo lines");
        // Other shortcuts are left to the window.
        assert!(!press(&mut line, "k", true, false).used);
    }
}
