//! A shell in a running container: its screen as vt100 keeps it, the keys a person types as the bytes a terminal
//! sends, and the screen's rows as styled text to draw.

use crate::client::Closer;
use rune::text::{Span, TextHighlight};
use rune::{Color, Key, KeyEvent};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};

/// Rows the screen keeps after they scroll off its top.
const SCROLLBACK: usize = 1000;

/// What the shell's output is drawn into: written by the thread that reads it, read by the view.
pub type Screen = Arc<Mutex<vt100::Parser>>;

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Nothing asked for a shell yet, or the one before was for another container.
    Idle,
    Opening,
    Open,
    /// The shell exited or could not start; the words say why when something went wrong.
    Ended(Option<String>),
}

pub struct Terminal {
    /// The container the shell runs in.
    pub of: Option<String>,
    pub state: State,
    pub screen: Screen,
    /// Rows and columns the pane holds, once it has been laid out.
    pub size: Option<(u16, u16)>,
    /// Whether a redraw for output already waits, so a flood of output asks for one at a time.
    pub pending: Arc<AtomicBool>,
    /// Counts the shells begun and closed, so what one that was replaced still sends is dropped.
    pub generation: u64,
    /// The size the shell was asked to start at.
    asked: Option<(u16, u16)>,
    exec: Option<String>,
    input: Option<Sender<Vec<u8>>>,
    closer: Option<Closer>,
}

impl Default for Terminal {
    fn default() -> Self {
        Terminal {
            of: None,
            state: State::Idle,
            screen: Arc::new(Mutex::new(parser((24, 80)))),
            size: None,
            pending: Arc::new(AtomicBool::new(false)),
            generation: 0,
            asked: None,
            exec: None,
            input: None,
            closer: None,
        }
    }
}

/// Locks `screen`. A panic inside the terminal parser can leave its grid, cursor and half-read escape sequence out of
/// step with each other, so a screen whose lock was poisoned starts over blank at the same size rather than drawing
/// from that state; the next output from the shell fills it again.
pub fn lock_screen(screen: &Mutex<vt100::Parser>) -> MutexGuard<'_, vt100::Parser> {
    screen.lock().unwrap_or_else(|poisoned| {
        let mut parser_now = poisoned.into_inner();
        let (rows, cols) = parser_now.screen().size();
        *parser_now = parser((rows.get(), cols.get()));
        screen.clear_poison();
        parser_now
    })
}

fn parser((rows, cols): (u16, u16)) -> vt100::Parser {
    let one = NonZeroU16::MIN;
    vt100::Parser::new(NonZeroU16::new(rows).unwrap_or(one), NonZeroU16::new(cols).unwrap_or(one), SCROLLBACK)
}

impl Terminal {
    /// Starts over for a shell in container `of` at the pane's size; returns the new shell's generation.
    pub fn begin(&mut self, of: String) -> u64 {
        self.close();
        self.asked = self.size;
        self.of = Some(of);
        self.state = State::Opening;
        self.screen = Arc::new(Mutex::new(parser(self.size.unwrap_or((24, 80)))));
        self.pending = Arc::new(AtomicBool::new(false));
        self.generation
    }

    /// The shell answered: what it is called, where its input goes and what ends it. Returns the size to tell it
    /// when the pane was resized while it was starting.
    pub fn opened(&mut self, exec: String, input: Sender<Vec<u8>>, closer: Closer) -> Option<(String, (u16, u16))> {
        let resized = self.size.filter(|size| Some(*size) != self.asked).map(|size| (exec.clone(), size));
        self.exec = Some(exec);
        self.input = Some(input);
        self.closer = Some(closer);
        self.state = State::Open;
        resized
    }

    pub fn ended(&mut self, why: Option<String>) {
        self.exec = None;
        self.input = None;
        self.closer = None;
        self.state = State::Ended(why);
    }

    /// Ends the shell, which exits once its input is gone. What it still sends after is dropped: it is no longer the
    /// app's shell, whichever container the terminal shows next.
    pub fn close(&mut self) {
        self.generation += 1;
        if let Some(closer) = self.closer.take() {
            closer.close();
        }
        self.exec = None;
        self.input = None;
        if self.state == State::Open || self.state == State::Opening {
            self.state = State::Idle;
        }
    }

    pub fn send(&self, bytes: Vec<u8>) {
        if let Some(input) = &self.input {
            let _ = input.send(bytes);
        }
    }

    /// Pasted text, marked as pasted when the program in the shell asked for that.
    pub fn paste(&self, text: &str) {
        let bracketed = lock_screen(&self.screen).screen().bracketed_paste();
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        self.send(if bracketed { format!("\x1b[200~{text}\x1b[201~") } else { text }.into_bytes());
    }

    /// The pane now holds `size`; returns the shell to tell when it changed, so the program in it redraws.
    pub fn resize(&mut self, size: (u16, u16)) -> Option<String> {
        if self.size == Some(size) {
            return None;
        }
        self.size = Some(size);
        let one = NonZeroU16::MIN;
        let (rows, cols) = (NonZeroU16::new(size.0).unwrap_or(one), NonZeroU16::new(size.1).unwrap_or(one));
        lock_screen(&self.screen).set_size(rows, cols);
        self.exec.clone()
    }

    /// The bytes for key `ev`, or none when the terminal leaves the key to the app.
    pub fn key(&self, ev: &KeyEvent) -> Option<Vec<u8>> {
        let cursor = lock_screen(&self.screen).screen().application_cursor();
        key_bytes(ev, cursor)
    }

    pub fn take_pending(&self) {
        self.pending.store(false, Ordering::Release);
    }
}

impl crate::App {
    /// Shows the chosen container's shell (opening it when there is none yet), its log, its snapshots or its settings.
    pub fn show(&mut self, tab: crate::Tab) {
        self.tab = tab;
        self.want_terminal();
        self.want_snapshots();
        self.want_details();
    }

    /// Opens a shell in the chosen container when its pane shows the terminal, the container runs and the pane has a
    /// size; a shell in another container is ended first. A shell that ended stays ended until asked for again.
    pub fn want_terminal(&mut self) {
        let chosen = self.chosen().map(|c| (c.id.clone(), c.running()));
        let Some((id, running)) = chosen else {
            self.terminal.close();
            return;
        };
        if self.terminal.of.as_ref() != Some(&id) {
            self.terminal.close();
            self.terminal.of = Some(id);
            self.terminal.state = State::Idle;
        }
        if self.tab == crate::Tab::Terminal
            && running
            && self.terminal.size.is_some()
            && self.terminal.state == State::Idle
        {
            self.open_terminal();
        }
    }

    /// Pasted text goes to the shown shell; no field takes it while one is on screen.
    pub fn paste(&mut self, text: &str) {
        if self.place == crate::places::Place::Containers
            && self.tab == crate::Tab::Terminal
            && self.terminal.state == State::Open
        {
            self.terminal.paste(text);
        }
    }

    pub fn open_terminal(&mut self) {
        let (Some(live), Some(id), Some(size)) = (&self.live, self.selected.clone(), self.terminal.size) else {
            return;
        };
        let generation = self.terminal.begin(id.clone());
        live.open_terminal(id, generation, size, self.terminal.screen.clone(), self.terminal.pending.clone());
    }

    /// The screen's room is `width` by `height` points: as many rows and columns of `mono` as fit.
    pub fn terminal_laid_out(&mut self, width: f32, height: f32, mono: rune::TextStyle) {
        let advance = rune::text::measure("0", &[], mono, None).0.max(1.0);
        let cols = (width / advance).floor().clamp(1.0, 1000.0) as u16;
        let rows = (height / mono.line_height.max(1.0)).floor().clamp(1.0, 1000.0) as u16;
        if let Some(exec) = self.terminal.resize((rows, cols))
            && let Some(live) = &self.live
        {
            live.resize_terminal(exec, (rows, cols));
        }
        self.want_terminal();
    }

    /// A key typed while the shell has focus: sent to it, or left to the app. Cmd-V is left too: it comes back as a
    /// paste, as the Edit menu's does.
    pub fn terminal_key(&mut self, ev: &KeyEvent) -> bool {
        if self.terminal.state != State::Open {
            return false;
        }
        match self.terminal.key(ev) {
            Some(bytes) => {
                self.terminal.send(bytes);
                true
            }
            None => false,
        }
    }
}

/// What a terminal sends for a key: text as it was typed (Option's characters too, never as Escape plus a letter),
/// Control with a letter as its control byte, and the escape sequences of the keys that type nothing. Arrows follow
/// the program's cursor mode. Command chords are the app's, Cmd-Q among them.
pub fn key_bytes(ev: &KeyEvent, application_cursor: bool) -> Option<Vec<u8>> {
    let arrow = |c: char| {
        let lead = if application_cursor { "\x1bO" } else { "\x1b[" };
        format!("{lead}{c}").into_bytes()
    };
    let bytes = match &ev.key {
        Key::Text(text) if ev.mods.ctrl => {
            let mut chars = text.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => vec![control(c)?],
                _ => text.as_bytes().to_vec(),
            }
        }
        Key::Text(text) => text.as_bytes().to_vec(),
        Key::Enter => b"\r".to_vec(),
        Key::Backspace => vec![0x7f],
        Key::Tab if ev.mods.shift => b"\x1b[Z".to_vec(),
        Key::Tab => b"\t".to_vec(),
        Key::Escape => vec![0x1b],
        Key::Up => arrow('A'),
        Key::Down => arrow('B'),
        Key::Right => arrow('C'),
        Key::Left => arrow('D'),
        Key::Home => arrow('H'),
        Key::End => arrow('F'),
        Key::Insert => b"\x1b[2~".to_vec(),
        Key::Delete => b"\x1b[3~".to_vec(),
        Key::PageUp => b"\x1b[5~".to_vec(),
        Key::PageDown => b"\x1b[6~".to_vec(),
        Key::Function(n @ 1..=4) => format!("\x1bO{}", (b'P' + n - 1) as char).into_bytes(),
        Key::Function(n) => {
            let code = match n {
                5 => 15,
                6 => 17,
                7 => 18,
                8 => 19,
                9 => 20,
                10 => 21,
                11 => 23,
                12 => 24,
                _ => return None,
            };
            format!("\x1b[{code}~").into_bytes()
        }
        _ => return None,
    };
    Some(bytes)
}

/// The control byte Control and `c` make: a letter's place in the alphabet, and the few punctuation keys terminals
/// give one. A character that already is a control byte goes as it is.
fn control(c: char) -> Option<u8> {
    match c {
        'a'..='z' => Some(c as u8 - b'a' + 1),
        'A'..='Z' => Some(c as u8 - b'A' + 1),
        '@' | ' ' | '2' => Some(0),
        '[' | '3' => Some(0x1b),
        '\\' | '4' => Some(0x1c),
        ']' | '5' => Some(0x1d),
        '^' | '6' => Some(0x1e),
        '_' | '-' | '7' => Some(0x1f),
        '?' | '8' => Some(0x7f),
        c if (c as u32) < 0x20 => Some(c as u8),
        _ => None,
    }
}

/// The colours a screen is drawn in: the pane's own text and background, and whether the background is light, which
/// darkens the palette's pale colours so they stay readable.
#[derive(Clone, Copy)]
pub struct Ink {
    pub text: Color,
    pub background: Color,
    pub light: bool,
}

/// One row of the screen as text to draw: its characters, their styles and the backgrounds behind them.
pub struct Line {
    pub text: String,
    pub spans: Vec<Span>,
    pub fills: Vec<TextHighlight>,
}

#[derive(Clone, Copy, PartialEq)]
struct Style {
    fg: Option<Color>,
    bg: Option<Color>,
    bold: bool,
    italic: bool,
    underline: bool,
}

/// The visible rows of `screen`, with the cursor drawn as a block where the program shows it when `cursor`.
/// `fill_height` pads each background to fill its row, so backgrounds of rows that touch meet.
pub fn lines(screen: &vt100::Screen, ink: Ink, fill_height: f32, cursor: bool) -> Vec<Line> {
    let (rows, cols) = screen.size();
    let cursor = (cursor && !screen.hide_cursor() && screen.scrollback() == 0).then(|| screen.cursor_position());
    (0..rows.get())
        .map(|row| {
            let mut text = String::new();
            let mut runs: Vec<(usize, usize, Style)> = Vec::new();
            for col in 0..cols.get() {
                let Some(cell) = screen.cell(row, col) else { continue };
                if cell.is_wide_continuation() {
                    continue;
                }
                let start = text.len();
                text.push_str(if cell.has_contents() { cell.contents() } else { " " });
                let mut style = style(cell, ink);
                if cursor == Some((row, col)) {
                    style.bg = Some(style.fg.unwrap_or(ink.text));
                    style.fg = Some(ink.background);
                }
                match runs.last_mut() {
                    Some((_, end, last)) if *last == style => *end = text.len(),
                    _ => runs.push((start, text.len(), style)),
                }
            }
            let plain = Style { fg: None, bg: None, bold: false, italic: false, underline: false };
            if let Some(&(start, _, last)) = runs.last()
                && last == plain
            {
                let kept = text[start..].trim_end().len();
                text.truncate(start + kept);
                runs.pop();
                if kept > 0 {
                    runs.push((start, start + kept, plain));
                }
            }
            let mut line = Line { text, spans: Vec::new(), fills: Vec::new() };
            for (start, end, style) in runs {
                if style.fg.is_some() || style.bold || style.italic || style.underline {
                    let mut span = Span::new(start, end);
                    if let Some(fg) = style.fg {
                        span = span.color(fg);
                    }
                    if style.bold {
                        span = span.bold();
                    }
                    if style.italic {
                        span = span.italic();
                    }
                    if style.underline {
                        span = span.underline(style.fg.unwrap_or(ink.text));
                    }
                    line.spans.push(span);
                }
                if let Some(bg) = style.bg {
                    line.fills.push(TextHighlight::new(start..end, bg).pad(0.0).radius(0.0).vpad(fill_height));
                }
            }
            line
        })
        .collect()
}

fn style(cell: &vt100::Cell, ink: Ink) -> Style {
    let mut fg = color(cell.fgcolor(), ink, cell.bold());
    let mut bg = color(cell.bgcolor(), ink, false);
    if cell.inverse() {
        (fg, bg) = (Some(bg.unwrap_or(ink.background)), Some(fg.unwrap_or(ink.text)));
    }
    if cell.dim() {
        fg = Some(fg.unwrap_or(ink.text).alpha(0.6));
    }
    Style { fg, bg, bold: cell.bold(), italic: cell.italic(), underline: cell.underline() }
}

/// A cell's colour: none for the default, the palette's for an index, and the colour itself for one given whole.
/// Bold makes the first eight colours their bright forms, as terminals do.
fn color(color: vt100::Color, ink: Ink, bold: bool) -> Option<Color> {
    match color {
        vt100::Color::Default => None,
        vt100::Color::Idx(i) if bold && i < 8 => Some(palette(i + 8, ink.light)),
        vt100::Color::Idx(i) => Some(palette(i, ink.light)),
        vt100::Color::Rgb(r, g, b) => Some(rgb(r, g, b)),
    }
}

/// The 256 colours of xterm: sixteen named ones, a 6×6×6 cube and a run of greys. On a light background the white,
/// yellow and pale ones are darkened, so text in them can be read.
fn palette(i: u8, light: bool) -> Color {
    const DARK: [(u8, u8, u8); 16] = [
        (0x1e, 0x1e, 0x1e),
        (0xe0, 0x5a, 0x5a),
        (0x5f, 0xc8, 0x6e),
        (0xe5, 0xc0, 0x4b),
        (0x5c, 0x9c, 0xf5),
        (0xc6, 0x78, 0xdd),
        (0x4f, 0xc1, 0xd1),
        (0xd4, 0xd4, 0xd4),
        (0x76, 0x76, 0x76),
        (0xff, 0x7b, 0x72),
        (0x7e, 0xe7, 0x87),
        (0xf8, 0xd8, 0x6a),
        (0x79, 0xb8, 0xff),
        (0xd2, 0xa8, 0xff),
        (0x76, 0xe3, 0xea),
        (0xff, 0xff, 0xff),
    ];
    const LIGHT: [(u8, u8, u8); 16] = [
        (0x24, 0x29, 0x2f),
        (0xc0, 0x2d, 0x2d),
        (0x1a, 0x7f, 0x37),
        (0x8a, 0x63, 0x00),
        (0x09, 0x5b, 0xc9),
        (0x82, 0x50, 0xdf),
        (0x0b, 0x76, 0x84),
        (0x5c, 0x5c, 0x5c),
        (0x6e, 0x77, 0x81),
        (0xd1, 0x24, 0x2f),
        (0x2a, 0x8c, 0x48),
        (0x9a, 0x6c, 0x00),
        (0x21, 0x8b, 0xff),
        (0xa4, 0x75, 0xf9),
        (0x1b, 0x7c, 0x83),
        (0x3a, 0x3a, 0x3a),
    ];
    let named = if light { &LIGHT } else { &DARK };
    if let Some(&(r, g, b)) = named.get(usize::from(i)) {
        return rgb(r, g, b);
    }
    match i {
        16..=231 => {
            let n = i - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            rgb(level(n / 36), level(n / 6 % 6), level(n % 6))
        }
        _ => {
            let v = 8 + (i - 232) * 10;
            rgb(v, v, v)
        }
    }
}

fn rgb(r: u8, g: u8, b: u8) -> Color {
    let channel = |v: u8| rune::color::srgb_decode(v as f32 / 255.0);
    Color { r: channel(r), g: channel(g), b: channel(b), a: 1.0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::Mods;

    #[test]
    fn a_screen_poisoned_mid_update_starts_over_blank_at_its_size() {
        let screen: Screen = Arc::new(Mutex::new(parser((5, 20))));
        lock_screen(&screen).process(b"before");
        let held = screen.clone();
        let _ = std::thread::spawn(move || {
            let _guard = held.lock();
            panic!("the parser broke mid-update");
        })
        .join();
        assert!(screen.is_poisoned());

        let parser = lock_screen(&screen);
        let (rows, cols) = parser.screen().size();
        assert_eq!((rows.get(), cols.get()), (5, 20));
        assert!(parser.screen().contents().is_empty());
        drop(parser);
        assert!(!screen.is_poisoned());
    }

    fn key(key: Key, mods: Mods) -> Option<Vec<u8>> {
        key_bytes(&KeyEvent { key, mods }, false)
    }

    #[test]
    fn keys_become_the_bytes_a_terminal_sends() {
        let none = Mods::default();
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        let option = Mods { alt: true, ..Mods::default() };
        assert_eq!(key(Key::Text("c".into()), ctrl), Some(vec![3]), "Control-C interrupts");
        assert_eq!(key(Key::Text("D".into()), ctrl), Some(vec![4]));
        assert_eq!(
            key(Key::Text("|".into()), option),
            Some(b"|".to_vec()),
            "Option's characters are typed as they are"
        );
        assert_eq!(key(Key::Text("ş".into()), none), Some("ş".as_bytes().to_vec()));
        assert_eq!(key(Key::Enter, none), Some(b"\r".to_vec()));
        assert_eq!(key(Key::Backspace, none), Some(vec![0x7f]));
        assert_eq!(key(Key::Up, none), Some(b"\x1b[A".to_vec()));
        assert_eq!(key_bytes(&KeyEvent { key: Key::Up, mods: none }, true), Some(b"\x1bOA".to_vec()));
        assert_eq!(key(Key::Function(5), none), Some(b"\x1b[15~".to_vec()));
        assert_eq!(key(Key::Command('q'), Mods { cmd: true, ..Mods::default() }), None, "Cmd-Q is the app's");
    }

    #[test]
    fn a_closed_shell_is_never_taken_for_the_next() {
        let mut terminal = Terminal::default();
        let first = terminal.begin("a".into());
        terminal.close();
        assert_ne!(terminal.generation, first, "what the closed shell sends after is dropped");
        let second = terminal.begin("b".into());
        assert_ne!(second, first);
        assert_eq!(terminal.state, State::Opening);
    }

    #[test]
    fn a_screen_becomes_rows_of_styled_text() {
        let mut parser = parser((3, 20));
        parser.process(b"plain \x1b[31mred\x1b[0m\r\n\x1b[7minverse\x1b[0m\r\n$ ");
        let ink = Ink { text: rgb(255, 255, 255), background: rgb(0, 0, 0), light: false };
        let rows = lines(parser.screen(), ink, 2.0, true);
        assert_eq!(rows[0].text, "plain red");
        assert_eq!(rows[0].spans.len(), 1);
        assert_eq!((rows[0].spans[0].start, rows[0].spans[0].end), (6, 9));
        assert_eq!(rows[1].text, "inverse");
        assert_eq!(rows[1].fills.len(), 1, "an inverse cell is drawn on a background");
        assert_eq!(rows[2].text, "$  ", "the cursor's cell is kept to draw it");
        assert_eq!((rows[2].fills[0].start, rows[2].fills[0].end), (2, 3));
    }
}
