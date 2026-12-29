use egui::{Color32, Event, FontId, Key, Modifiers, Painter, Pos2, Rect, Stroke, Vec2};

const SCROLLBACK_LEN: usize = 5000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellPos {
    pub row: u16,
    pub col: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub anchor: CellPos,
    pub head: CellPos,
}

impl Selection {
    pub fn ordered(&self) -> (CellPos, CellPos) {
        if (self.anchor.row, self.anchor.col) <= (self.head.row, self.head.col) {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    pub fn contains(&self, row: u16, col: u16) -> bool {
        let (start, end) = self.ordered();
        if row < start.row || row > end.row {
            return false;
        }
        if start.row == end.row {
            col >= start.col && col <= end.col
        } else if row == start.row {
            col >= start.col
        } else if row == end.row {
            col <= end.col
        } else {
            true
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RenderMetrics {
    pub fit_cols: u16,
    pub fit_rows: u16,
    pub cell_width: f32,
    pub cell_height: f32,
    pub inner_rect: Rect,
}

impl RenderMetrics {
    pub fn pos_to_cell(&self, pos: Pos2) -> CellPos {
        let col = ((pos.x - self.inner_rect.left()) / self.cell_width)
            .floor()
            .clamp(0.0, (self.fit_cols.saturating_sub(1)) as f32) as u16;
        let row = ((pos.y - self.inner_rect.top()) / self.cell_height)
            .floor()
            .clamp(0.0, (self.fit_rows.saturating_sub(1)) as f32) as u16;
        CellPos { row, col }
    }
}

pub struct TerminalEmulator {
    parser: vt100::Parser,
    pub cols: u16,
    pub rows: u16,
    pub scroll_offset: usize,
    pub selection: Option<Selection>,
}

impl TerminalEmulator {
    pub fn new(cols: u16, rows: u16) -> Self {
        let cols = cols.max(20);
        let rows = rows.max(5);
        Self {
            parser: vt100::Parser::new(rows, cols, SCROLLBACK_LEN),
            cols,
            rows,
            scroll_offset: 0,
            selection: None,
        }
    }

    pub fn process(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
        if self.scroll_offset > 0 {
            self.parser.set_scrollback(self.scroll_offset);
        }
    }

    pub fn write_local_line(&mut self, msg: &str) {
        let line = format!("\r\n\x1b[38;5;75m[rust-mssh] {msg}\x1b[0m\r\n");
        self.process(line.as_bytes());
    }

    pub fn write_error_line(&mut self, msg: &str) {
        let line = format!("\r\n\x1b[38;5;203m[错误] {msg}\x1b[0m\r\n");
        self.process(line.as_bytes());
    }

    /// Resize emulator if needed. Returns `true` if dimensions actually changed.
    pub fn resize_if_needed(&mut self, cols: u16, rows: u16) -> bool {
        let cols = cols.clamp(16, 400);
        let rows = rows.clamp(4, 200);
        if cols != self.cols || rows != self.rows {
            self.cols = cols;
            self.rows = rows;
            self.parser.set_size(rows, cols);
            true
        } else {
            false
        }
    }

    pub fn scroll_by(&mut self, delta_lines: isize) {
        if delta_lines > 0 {
            self.scroll_offset = self
                .scroll_offset
                .saturating_add(delta_lines as usize)
                .min(SCROLLBACK_LEN);
        } else {
            self.scroll_offset = self.scroll_offset.saturating_sub((-delta_lines) as usize);
        }
        self.parser.set_scrollback(self.scroll_offset);
        self.scroll_offset = self.parser.screen().scrollback();
    }

    pub fn reset_scroll(&mut self) {
        if self.scroll_offset != 0 {
            self.scroll_offset = 0;
            self.parser.set_scrollback(0);
        }
    }

    pub fn start_selection(&mut self, pos: CellPos) {
        self.selection = Some(Selection {
            anchor: pos,
            head: pos,
        });
    }

    pub fn update_selection(&mut self, pos: CellPos) {
        if let Some(sel) = &mut self.selection {
            sel.head = pos;
        } else {
            self.start_selection(pos);
        }
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    pub fn has_non_empty_selection(&self) -> bool {
        self.selected_text().map_or(false, |s| !s.is_empty())
    }

    /// Double-click word selection at `(row, col)`.
    pub fn select_word_at(&mut self, pos: CellPos) {
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        if pos.row >= rows || pos.col >= cols {
            return;
        }
        let is_word_char = |c: &str| {
            !c.is_empty()
                && c.chars().all(|ch| {
                    ch.is_alphanumeric()
                        || matches!(ch, '_' | '-' | '.' | '/' | ':' | '@' | '~')
                })
        };

        let mut left = pos.col;
        while left > 0 {
            if let Some(cell) = screen.cell(pos.row, left - 1) {
                if is_word_char(&cell.contents()) {
                    left -= 1;
                    continue;
                }
            }
            break;
        }
        let mut right = pos.col;
        while right + 1 < cols {
            if let Some(cell) = screen.cell(pos.row, right + 1) {
                if is_word_char(&cell.contents()) {
                    right += 1;
                    continue;
                }
            }
            break;
        }
        self.selection = Some(Selection {
            anchor: CellPos {
                row: pos.row,
                col: left,
            },
            head: CellPos {
                row: pos.row,
                col: right,
            },
        });
    }

    /// Extract currently selected text from the visible screen.
    pub fn selected_text(&self) -> Option<String> {
        let sel = self.selection?;
        let (start, end) = sel.ordered();
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();

        let mut lines = Vec::new();
        for row in start.row..=end.row.min(rows.saturating_sub(1)) {
            let c_start = if row == start.row { start.col } else { 0 };
            let c_end = if row == end.row {
                end.col.min(cols.saturating_sub(1))
            } else {
                cols.saturating_sub(1)
            };

            let mut line = String::new();
            for col in c_start..=c_end {
                if let Some(cell) = screen.cell(row, col) {
                    if cell.is_wide_continuation() {
                        continue;
                    }
                    let txt = cell.contents();
                    if txt.is_empty() {
                        line.push(' ');
                    } else {
                        line.push_str(&txt);
                    }
                }
            }
            lines.push(line.trim_end().to_string());
        }

        let joined = lines.join("\n");
        if joined.is_empty() {
            None
        } else {
            Some(joined)
        }
    }

    /// Render the VT100 screen inside `rect` and return `RenderMetrics`.
    pub fn render(
        &self,
        painter: &Painter,
        rect: Rect,
        font_size: f32,
        is_focused: bool,
    ) -> RenderMetrics {
        let bg_default = Color32::from_rgb(13, 17, 23);
        let fg_default = Color32::from_rgb(226, 232, 240);
        let sel_bg = Color32::from_rgba_unmultiplied(59, 130, 246, 105);

        painter.rect_filled(rect, 0.0, bg_default);

        let font_id = FontId::monospace(font_size);
        let cell_width = painter
            .fonts_mut(|f| f.glyph_width(&font_id, 'W'))
            .max(font_size * 0.58);
        let cell_height = (font_size * 1.32).ceil();

        let padding = 6.0;
        let inner = rect.shrink(padding);
        let fit_cols = ((inner.width() / cell_width).floor() as i32).clamp(16, 400) as u16;
        let fit_rows = ((inner.height() / cell_height).floor() as i32).clamp(4, 200) as u16;

        let screen = self.parser.screen();
        let (screen_rows, screen_cols) = screen.size();
        let draw_rows = screen_rows.min(fit_rows);
        let draw_cols = screen_cols.min(fit_cols);

        for row in 0..draw_rows {
            let y = inner.top() + (row as f32) * cell_height;
            let mut col = 0u16;
            while col < draw_cols {
                let Some(cell) = screen.cell(row, col) else {
                    col += 1;
                    continue;
                };

                if cell.is_wide_continuation() {
                    col += 1;
                    continue;
                }

                let mut fg = vt_color_to_egui(cell.fgcolor(), fg_default, false);
                let mut bg = vt_color_to_egui(cell.bgcolor(), bg_default, true);
                if cell.inverse() {
                    std::mem::swap(&mut fg, &mut bg);
                }

                let span_cols = if cell.is_wide() { 2 } else { 1 };
                let x = inner.left() + (col as f32) * cell_width;
                let cell_rect = Rect::from_min_size(
                    Pos2::new(x, y),
                    Vec2::new(cell_width * span_cols as f32, cell_height),
                );

                if bg != bg_default {
                    painter.rect_filled(cell_rect, 0.0, bg);
                }

                if let Some(sel) = self.selection {
                    if sel.contains(row, col) {
                        painter.rect_filled(cell_rect, 0.0, sel_bg);
                    }
                }

                let contents = cell.contents();
                if !contents.is_empty() && contents != " " {
                    painter.text(
                        Pos2::new(x, y),
                        egui::Align2::LEFT_TOP,
                        contents,
                        font_id.clone(),
                        fg,
                    );
                }

                if cell.underline() {
                    let uy = y + cell_height - 1.5;
                    painter.line_segment(
                        [
                            Pos2::new(x, uy),
                            Pos2::new(x + cell_width * span_cols as f32, uy),
                        ],
                        Stroke::new(1.0_f32, fg),
                    );
                }

                col += span_cols;
            }
        }

        // Draw cursor when at live bottom (not scrolled back)
        if self.scroll_offset == 0 && !screen.hide_cursor() {
            let (cur_row, cur_col) = screen.cursor_position();
            if cur_row < draw_rows && cur_col < draw_cols {
                let cx = inner.left() + (cur_col as f32) * cell_width;
                let cy = inner.top() + (cur_row as f32) * cell_height;
                let cursor_rect =
                    Rect::from_min_size(Pos2::new(cx, cy), Vec2::new(cell_width, cell_height));
                if is_focused {
                    painter.rect_filled(
                        cursor_rect,
                        0.0,
                        Color32::from_rgba_unmultiplied(96, 165, 250, 175),
                    );
                } else {
                    painter.rect_stroke(
                        cursor_rect,
                        0.0,
                        Stroke::new(1.0_f32, Color32::from_rgb(100, 116, 139)),
                        egui::StrokeKind::Inside,
                    );
                }
            }
        }

        RenderMetrics {
            fit_cols,
            fit_rows,
            cell_width,
            cell_height,
            inner_rect: inner,
        }
    }
}

fn vt_color_to_egui(color: vt100::Color, default: Color32, is_bg: bool) -> Color32 {
    match color {
        vt100::Color::Default => default,
        vt100::Color::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
        vt100::Color::Idx(idx) => ansi_256_to_rgb(idx, is_bg),
    }
}

fn ansi_256_to_rgb(idx: u8, is_bg: bool) -> Color32 {
    // Refined Tokyo Night inspired ANSI palette
    const ANSI_16: [(u8, u8, u8); 16] = [
        (26, 31, 44),    // 0 black
        (247, 118, 142), // 1 red
        (158, 206, 106), // 2 green
        (224, 175, 104), // 3 yellow
        (122, 162, 247), // 4 blue
        (187, 154, 247), // 5 magenta
        (125, 207, 255), // 6 cyan
        (192, 202, 245), // 7 white
        (86, 95, 137),   // 8 bright black
        (255, 137, 157), // 9 bright red
        (185, 242, 124), // 10 bright green
        (255, 200, 118), // 11 bright yellow
        (141, 176, 255), // 12 bright blue
        (202, 169, 255), // 13 bright magenta
        (154, 224, 255), // 14 bright cyan
        (240, 244, 255), // 15 bright white
    ];

    if idx < 16 {
        let (r, g, b) = ANSI_16[idx as usize];
        return Color32::from_rgb(r, g, b);
    }
    if idx < 232 {
        let v = idx - 16;
        let r = v / 36;
        let g = (v % 36) / 6;
        let b = v % 6;
        let scale = |c: u8| if c == 0 { 0 } else { 55 + c * 40 };
        return Color32::from_rgb(scale(r), scale(g), scale(b));
    }
    let gray = 8 + (idx - 232) * 10;
    if is_bg && gray < 20 {
        Color32::from_rgb(16, 20, 28)
    } else {
        Color32::from_rgb(gray, gray, gray)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranslatedInput {
    Bytes(Vec<u8>),
    Enter,
    Paste(String),
    CopyOrInterrupt,
}

/// Convert an `egui::Event` into terminal byte sequences.
pub fn translate_egui_event(event: &Event) -> Option<TranslatedInput> {
    match event {
        Event::Copy => Some(TranslatedInput::CopyOrInterrupt),
        Event::Cut => Some(TranslatedInput::Bytes(vec![0x18])), // Ctrl+X
        Event::Paste(text) => {
            if !text.is_empty() {
                Some(TranslatedInput::Paste(text.clone()))
            } else {
                None
            }
        }
        Event::Text(text) => {
            let filtered: String = text.chars().filter(|&c| c as u32 >= 0x20).collect();
            if !filtered.is_empty() {
                Some(TranslatedInput::Bytes(filtered.into_bytes()))
            } else {
                None
            }
        }
        Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => translate_key(*key, *modifiers),
        _ => None,
    }
}

fn translate_key(key: Key, modifiers: Modifiers) -> Option<TranslatedInput> {
    // Ctrl+<key> control codes (Ctrl+D -> 0x04, Ctrl+Z -> 0x1a, etc.)
    if modifiers.ctrl && !modifiers.alt && !modifiers.shift {
        if let Some(ctrl_byte) = key_to_ctrl_byte(key) {
            return Some(TranslatedInput::Bytes(vec![ctrl_byte]));
        }
    }

    let bytes: &[u8] = match key {
        Key::Enter => return Some(TranslatedInput::Enter),
        Key::Backspace => b"\x7f",
        Key::Tab => {
            if modifiers.shift {
                b"\x1b[Z"
            } else {
                b"\t"
            }
        }
        Key::Escape => b"\x1b",
        Key::ArrowUp => b"\x1b[A",
        Key::ArrowDown => b"\x1b[B",
        Key::ArrowRight => b"\x1b[C",
        Key::ArrowLeft => b"\x1b[D",
        Key::Home => b"\x1b[H",
        Key::End => b"\x1b[F",
        Key::Delete => b"\x1b[3~",
        Key::Insert => b"\x1b[2~",
        Key::PageUp => b"\x1b[5~",
        Key::PageDown => b"\x1b[6~",
        Key::F1 => b"\x1bOP",
        Key::F2 => b"\x1bOQ",
        Key::F3 => b"\x1bOR",
        Key::F4 => b"\x1bOS",
        Key::F5 => b"\x1b[15~",
        Key::F6 => b"\x1b[17~",
        Key::F7 => b"\x1b[18~",
        Key::F8 => b"\x1b[19~",
        Key::F9 => b"\x1b[20~",
        Key::F10 => b"\x1b[21~",
        Key::F11 => b"\x1b[23~",
        Key::F12 => b"\x1b[24~",
        _ => return None,
    };

    Some(TranslatedInput::Bytes(bytes.to_vec()))
}

fn key_to_ctrl_byte(key: Key) -> Option<u8> {
    let b = match key {
        Key::A => 0x01,
        Key::B => 0x02,
        Key::C => 0x03,
        Key::D => 0x04,
        Key::E => 0x05,
        Key::F => 0x06,
        Key::G => 0x07,
        Key::H => 0x08,
        Key::I => 0x09,
        Key::J => 0x0a,
        Key::K => 0x0b,
        Key::L => 0x0c,
        Key::M => 0x0d,
        Key::N => 0x0e,
        Key::O => 0x0f,
        Key::P => 0x10,
        Key::Q => 0x11,
        Key::R => 0x12,
        Key::S => 0x13,
        Key::T => 0x14,
        Key::U => 0x15,
        Key::W => 0x17,
        Key::X => 0x18,
        Key::Y => 0x19,
        Key::Z => 0x1a,
        Key::OpenBracket => 0x1b,
        Key::Backslash => 0x1c,
        Key::CloseBracket => 0x1d,
        _ => return None,
    };
    Some(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_copy_and_cut_events() {
        assert_eq!(
            translate_egui_event(&Event::Copy),
            Some(TranslatedInput::CopyOrInterrupt)
        );
        assert_eq!(
            translate_egui_event(&Event::Cut),
            Some(TranslatedInput::Bytes(vec![0x18]))
        );
    }

    #[test]
    fn test_ctrl_d_and_ctrl_z() {
        let ev_d = Event::Key {
            key: Key::D,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::CTRL,
        };
        let ev_z = Event::Key {
            key: Key::Z,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::CTRL,
        };
        assert_eq!(
            translate_egui_event(&ev_d),
            Some(TranslatedInput::Bytes(vec![0x04]))
        );
        assert_eq!(
            translate_egui_event(&ev_z),
            Some(TranslatedInput::Bytes(vec![0x1a]))
        );
    }

    #[test]
    fn test_text_selection_extract() {
        let mut emu = TerminalEmulator::new(40, 10);
        emu.process(b"hello world\r\nsecond line");
        emu.start_selection(CellPos { row: 0, col: 6 });
        emu.update_selection(CellPos { row: 0, col: 10 });
        assert_eq!(emu.selected_text().as_deref(), Some("world"));
    }
}
