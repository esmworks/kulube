//! The chosen container's shell: its screen drawn row by row in the monospace face, and the keys typed while it has
//! focus sent to it.

use crate::App;
use crate::terminal::{Ink, State, lines};
use rune::{El, KeyEvent, TextStyle, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Kit};

/// Room between the pane's edge and the screen's first row and column.
const PAD: f32 = 10.0;

pub(super) fn terminal(s: &App, k: &Kit, running: bool) -> El {
    let mono = k.ty.mono;
    let frame = col()
        .key("terminal")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(PAD)
        .radius(k.radius.md)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_muted)
        .clip_rounded(k.radius.md)
        .focusable(true)
        .on_key(|s: &mut App, ev: &KeyEvent, _: &mut Tx| s.terminal_key(ev))
        .on_layout(move |s: &mut App, [_, _, w, h]| s.terminal_laid_out(w - 2.0 * PAD, h - 2.0 * PAD, mono));
    let words = |words: &str| frame.clone().center().child(text(words).font(k.ty.ui).color(k.c.text_faint));
    if !running {
        return words("Start the container to open a shell in it.");
    }
    match &s.terminal.state {
        State::Idle | State::Opening => words("Opening a shell…"),
        State::Ended(why) => {
            col().w_full().grow(1.0).min_h(0.0).gap(10.0).child(screen(s, k, frame, mono, false)).child(
                row()
                    .w_full()
                    .gap(12.0)
                    .center_y()
                    .child(
                        text(why.clone().unwrap_or_else(|| "The shell ended.".into()))
                            .font(k.ty.ui)
                            .color(k.c.text_faint)
                            .wrap(),
                    )
                    .child(
                        Button::new("Open again")
                            .variant(ButtonVariant::Outline)
                            .on_press(|s: &mut App| s.open_terminal())
                            .build(k)
                            .key("terminal-again"),
                    ),
            )
        }
        State::Open => screen(s, k, frame, mono, true),
    }
}

/// The shell's screen, its cursor drawn while the shell runs.
fn screen(s: &App, k: &Kit, frame: El, mono: TextStyle, cursor: bool) -> El {
    let ink = Ink { text: k.c.text_base, background: k.c.layer_01, light: k.c.layer_01.luminance() > 0.5 };
    let glyphs = rune::text::primary_extents(mono).map_or(mono.size * 1.2, |(up, down)| (up + down) * mono.size);
    let fill = ((mono.line_height - glyphs) / 2.0).max(0.0);
    let parser = s.terminal.screen.lock().unwrap_or_else(|e| e.into_inner());
    let rows = lines(parser.screen(), ink, fill, cursor);
    drop(parser);
    rows.into_iter().fold(frame, |frame, line| {
        frame.child(
            text(line.text)
                .font(mono)
                .color(k.c.text_base)
                .spans(line.spans)
                .text_highlights(line.fills)
                .h(mono.line_height),
        )
    })
}
