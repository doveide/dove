//! GPUI-free modal Vim editing engine for dove.
//!
//! # Architectural rule
//!
//! `dove-vim` is intentionally **100% GPUI-free** (depends only on `dove-types`,
//! `serde`, and `serde_json`). It reads buffer state through the pure
//! [`EditorBuffer`] trait and emits renderer-agnostic [`VimEffect`] values for
//! the host adapter in `crates/dove` to apply.

pub mod buffer;
pub mod effects;
pub mod engine;
pub mod key;
pub mod mappings;
pub mod mode;
pub mod motion;
pub mod shared;

pub use buffer::{AtomicSpan, EditorBuffer, StringBuffer, SyntaxObjectKind, expand_for_atomic_spans, snap_offset_for_atomic_spans};
pub use effects::{FeedResult, VimEffect};
pub use engine::VimEngine;
pub use key::{VimKey, VimKeyCode};
pub use mappings::{
    MappingMode, Rhs, VimConfig, VimMapping, compile_vim_map_object, mapping_modes_from_context, mapping_modes_from_predicate,
    parse_leader, parse_rhs_value, parse_send_keys, parse_vim_lhs, parse_vim_map_section, rhs_from_command,
};
pub use mode::VimMode;
pub use shared::{ClipboardOption, FindKind, JumpEntry, LastFind, LastSearch, Mark, RegisterEntry, VimShared};

#[cfg(test)]
mod tests {
    use dove_types::{CursorShape, Keystroke, Modifiers};

    use super::*;

    fn run(engine: &mut VimEngine, buf: &mut StringBuffer, shared: &mut VimShared, seq: &str) -> Vec<VimEffect> {
        let keys = VimKey::parse_sequence(seq);
        engine.send_keys(&keys, buf, shared, |b, eff| b.apply_effects(eff))
    }

    #[test]
    fn keystroke_and_vim_key_roundtrip() {
        let ks = Keystroke::parse("ctrl-v").unwrap();
        let vk = VimKey::from_keystroke(&ks).unwrap();
        assert_eq!(vk, VimKey::ctrl('v'));
        assert_eq!(vk.to_keystroke(), ks);

        let esc = Keystroke::parse("escape").unwrap();
        assert_eq!(VimKey::from_keystroke(&esc).unwrap(), VimKey::escape());

        let seq = VimKey::parse_sequence("mzggVGy`z");
        assert_eq!(seq.len(), 9);
        assert_eq!(seq[0], VimKey::char('m'));
        assert_eq!(seq[4], VimKey::char('V'));
        assert_eq!(seq[7], VimKey::char('`'));
        assert_eq!(seq[8], VimKey::char('z'));

        let special = VimKey::parse_sequence("<C-v>jj<Esc>");
        assert_eq!(special, vec![VimKey::ctrl('v'), VimKey::char('j'), VimKey::char('j'), VimKey::escape()]);
    }

    #[test]
    fn mode_metadata_cursor_shapes_and_text_input_blocking() {
        assert_eq!(VimMode::Normal.context_value(), "normal");
        assert_eq!(VimMode::Insert.context_value(), "insert");
        assert_eq!(VimMode::Visual.context_value(), "visual");
        assert_eq!(VimMode::VisualLine.context_value(), "visual_line");
        assert_eq!(VimMode::VisualBlock.context_value(), "visual_block");
        assert_eq!(VimMode::Replace.context_value(), "replace");
        assert_eq!(VimMode::OperatorPending.context_value(), "operator");

        assert!(VimMode::Normal.is_vim_control());
        assert!(!VimMode::Insert.is_vim_control());
        assert!(VimMode::Visual.is_vim_control());
        assert!(VimMode::Replace.is_vim_control());

        assert_eq!(VimMode::Insert.cursor_shape(), CursorShape::Bar);
        assert_eq!(VimMode::Normal.cursor_shape(), CursorShape::Block);
        assert_eq!(VimMode::Visual.cursor_shape(), CursorShape::Block);
        assert_eq!(VimMode::VisualLine.cursor_shape(), CursorShape::Block);
        assert_eq!(VimMode::VisualBlock.cursor_shape(), CursorShape::Block);
        assert_eq!(VimMode::Replace.cursor_shape(), CursorShape::Underline);
        assert_eq!(VimMode::OperatorPending.cursor_shape(), CursorShape::Underline);

        assert!(VimMode::Normal.blocks_text_input());
        assert!(VimMode::Visual.blocks_text_input());
        assert!(VimMode::OperatorPending.blocks_text_input());
        assert!(!VimMode::Insert.blocks_text_input());
        assert!(!VimMode::Replace.blocks_text_input());
    }

    #[test]
    fn layered_escape_fallthrough_and_app_chord_passthrough() {
        let mut engine = VimEngine::new();
        let mut buf = StringBuffer::new("hello world");
        let mut shared = VimShared::new();

        // Idle Normal mode: Escape returns Unhandled for app-level dismiss!
        let (res, eff) = engine.feed_key(VimKey::escape(), &buf, &mut shared);
        assert_eq!(res, FeedResult::Unhandled);
        assert!(eff.is_empty());

        // App chords (Ctrl+K, Cmd+P) pass through cleanly.
        let (res, _) = engine.feed_key(VimKey::ctrl('k'), &buf, &mut shared);
        assert_eq!(res, FeedResult::Unhandled);
        let cmd_p = VimKey::new(VimKeyCode::Char('p'), Modifiers { platform: true, ..Modifiers::NONE });
        let (res, _) = engine.feed_key(cmd_p, &buf, &mut shared);
        assert_eq!(res, FeedResult::Unhandled);

        // Insert -> Esc returns to Normal (Handled), sets Block cursor & blocks text input.
        run(&mut engine, &mut buf, &mut shared, "i");
        assert_eq!(engine.mode(), VimMode::Insert);
        assert_eq!(buf.cursor_shape, CursorShape::Bar);
        assert!(!buf.block_text_input);

        let (res, eff) = engine.feed_key(VimKey::escape(), &buf, &mut shared);
        assert_eq!(res, FeedResult::Handled);
        buf.apply_effects(&eff);
        assert_eq!(engine.mode(), VimMode::Normal);
        assert_eq!(buf.cursor_shape, CursorShape::Block);
        assert!(buf.block_text_input);

        // Visual -> Esc returns to Normal (Handled).
        run(&mut engine, &mut buf, &mut shared, "vll");
        assert_eq!(engine.mode(), VimMode::Visual);
        let (res, eff) = engine.feed_key(VimKey::escape(), &buf, &mut shared);
        assert_eq!(res, FeedResult::Handled);
        buf.apply_effects(&eff);
        assert_eq!(engine.mode(), VimMode::Normal);

        // Pending `2d` -> Esc clears pending state (Handled).
        run(&mut engine, &mut buf, &mut shared, "2d");
        assert_eq!(engine.mode(), VimMode::OperatorPending);
        assert_eq!(engine.pending_display(), "2d");
        let (res, eff) = engine.feed_key(VimKey::escape(), &buf, &mut shared);
        assert_eq!(res, FeedResult::Handled);
        buf.apply_effects(&eff);
        assert_eq!(engine.mode(), VimMode::Normal);
        assert!(!engine.has_pending());

        // Next Esc in idle Normal -> Unhandled!
        let (res, _) = engine.feed_key(VimKey::escape(), &buf, &mut shared);
        assert_eq!(res, FeedResult::Unhandled);
    }

    #[test]
    fn motions_counts_curswant_and_eol_clamping() {
        let mut engine = VimEngine::new();
        let mut buf = StringBuffer::new("abcdefghij\nhi\n0123456789").with_cursor(7);
        let mut shared = VimShared::new();

        // `j` onto short line clamps to last char ('i' at col 1), then `j` restores col 7 ('7')!
        run(&mut engine, &mut buf, &mut shared, "j");
        assert_eq!(buf.char_at(buf.cursor()), Some('i'));
        run(&mut engine, &mut buf, &mut shared, "j");
        assert_eq!(buf.char_at(buf.cursor()), Some('7'));

        // `0`, `$`, `^`, `gg`, `G`
        run(&mut engine, &mut buf, &mut shared, "0");
        assert_eq!(buf.char_at(buf.cursor()), Some('0'));
        run(&mut engine, &mut buf, &mut shared, "$");
        assert_eq!(buf.char_at(buf.cursor()), Some('9'));
        run(&mut engine, &mut buf, &mut shared, "gg");
        assert_eq!(buf.cursor(), 0);
        run(&mut engine, &mut buf, &mut shared, "2G");
        assert_eq!(buf.offset_to_line(buf.cursor()), 1);

        // Word motions and counts
        let mut wbuf = StringBuffer::new("one two_three four.five six");
        run(&mut engine, &mut wbuf, &mut shared, "w");
        assert_eq!(wbuf.cursor(), 4);
        run(&mut engine, &mut wbuf, &mut shared, "e");
        assert_eq!(wbuf.char_at(wbuf.cursor()), Some('e'));
        run(&mut engine, &mut wbuf, &mut shared, "b");
        assert_eq!(wbuf.cursor(), 4);
        run(&mut engine, &mut wbuf, &mut shared, "2W");
        assert_eq!(&wbuf.text[wbuf.cursor()..wbuf.cursor() + 3], "six");
    }

    #[test]
    fn find_char_and_repeat_semicolon_comma() {
        let mut engine = VimEngine::new();
        let mut buf = StringBuffer::new("call(old_arg, other)");
        let mut shared = VimShared::new();

        // Exact user workflow: `f(lcw` + typing `new_arg<Esc>`
        run(&mut engine, &mut buf, &mut shared, "f(lcwnew_arg<Esc>");
        assert_eq!(buf.text, "call(new_arg, other)");
        assert_eq!(engine.mode(), VimMode::Normal);

        // Undo reverses the entire `cw` + typing session in ONE atomic step!
        run(&mut engine, &mut buf, &mut shared, "u");
        assert_eq!(buf.text, "call(old_arg, other)");

        // Redo restores it.
        run(&mut engine, &mut buf, &mut shared, "<C-r>");
        assert_eq!(buf.text, "call(new_arg, other)");

        // `;` and `,` repeat last find
        let mut fbuf = StringBuffer::new("a,b,c,d");
        run(&mut engine, &mut fbuf, &mut shared, "f,");
        assert_eq!(fbuf.cursor(), 1);
        run(&mut engine, &mut fbuf, &mut shared, ";");
        assert_eq!(fbuf.cursor(), 3);
        run(&mut engine, &mut fbuf, &mut shared, ",");
        assert_eq!(fbuf.cursor(), 1);
    }

    #[test]
    fn marks_and_yank_whole_buffer_macro_sequence() {
        let mut engine = VimEngine::new();
        let mut buf = StringBuffer::new("alpha\nbeta\ngamma").with_cursor(8); // 't' in beta
        let mut shared = VimShared::new();
        shared.clipboard = ClipboardOption::System;

        // Exact user mapping: `mzggVGy`z`
        run(&mut engine, &mut buf, &mut shared, "mzggVGy`z");
        assert_eq!(engine.mode(), VimMode::Normal);
        assert_eq!(buf.cursor(), 8);
        assert_eq!(shared.register('"').unwrap().text, "alpha\nbeta\ngamma\n");
        assert_eq!(buf.system_clipboard.as_deref(), Some("alpha\nbeta\ngamma\n"));
        assert!(buf.last_yank_highlight.is_some());

        // External edit adjusts mark `z`!
        engine.text_changed(0..0, 4, &mut shared);
        assert_eq!(shared.mark('z').unwrap().offset, 12);
    }

    #[test]
    fn operators_text_objects_syntax_objects_and_dot_repeat() {
        let mut engine = VimEngine::new();
        let mut shared = VimShared::new();

        // `diw`, `ci"`, `da(`
        let mut buf = StringBuffer::new("let msg = \"hello world\";").with_cursor(13);
        run(&mut engine, &mut buf, &mut shared, "ci\"goodbye<Esc>");
        assert_eq!(buf.text, "let msg = \"goodbye\";");

        let mut pbuf = StringBuffer::new("foo(a, b) + bar(c)").with_cursor(5);
        run(&mut engine, &mut pbuf, &mut shared, "di(");
        assert_eq!(pbuf.text, "foo() + bar(c)");

        // Syntax text objects (`af`, `if`, `ac`, `ia`)
        let src = "fn add(a: i32, b: i32) { a + b }\nfn sub() {}";
        let mut sbuf = StringBuffer::new(src)
            .with_cursor(26)
            .with_syntax_range(SyntaxObjectKind::Function, false, 0..32)
            .with_syntax_range(SyntaxObjectKind::Function, true, 24..31);
        run(&mut engine, &mut sbuf, &mut shared, "dif");
        assert_eq!(sbuf.text, "fn add(a: i32, b: i32) {}\nfn sub() {}");

        let mut sbuf2 = StringBuffer::new(src).with_cursor(26).with_syntax_range(SyntaxObjectKind::Function, false, 0..32);
        run(&mut engine, &mut sbuf2, &mut shared, "daf");
        assert_eq!(sbuf2.text, "\nfn sub() {}");

        // `.` repeat for `dw` and `dd` and `cw...<Esc>`
        let mut rbuf = StringBuffer::new("one two three four");
        run(&mut engine, &mut rbuf, &mut shared, "dw.");
        assert_eq!(rbuf.text, "three four");

        let mut cbuf = StringBuffer::new("aaa bbb ccc");
        run(&mut engine, &mut cbuf, &mut shared, "cwXXX<Esc>w.");
        assert_eq!(cbuf.text, "XXX XXX ccc");

        // Indent `>>` / Outdent `<<`
        let mut ibuf = StringBuffer::new("hello\nworld");
        run(&mut engine, &mut ibuf, &mut shared, ">>");
        assert_eq!(ibuf.text, "    hello\nworld");
        run(&mut engine, &mut ibuf, &mut shared, "<<");
        assert_eq!(ibuf.text, "hello\nworld");

        // Replace mode `R`
        let mut rep = StringBuffer::new("abcdef");
        run(&mut engine, &mut rep, &mut shared, "RXY<Esc>");
        assert_eq!(rep.text, "XYcdef");
        assert_eq!(engine.mode(), VimMode::Normal);
    }

    #[test]
    fn visual_block_preserves_zero_width_carets_on_empty_lines() {
        let mut engine = VimEngine::new();
        let mut buf = StringBuffer::new("abc\n\n\ndef").with_cursor(1);
        let mut shared = VimShared::new();

        run(&mut engine, &mut buf, &mut shared, "<C-v>jjj");
        assert_eq!(engine.mode(), VimMode::VisualBlock);
        assert!(buf.preserve_zero_width_last);
        assert_eq!(buf.selections.len(), 4);
        assert_eq!(buf.selections[0], 1..2); // 'b'
        assert_eq!(buf.selections[1], 4..4); // empty line 1 zero-width caret preserved!
        assert_eq!(buf.selections[2], 5..5); // empty line 2 zero-width caret preserved!
        assert_eq!(buf.selections[3], 7..8); // 'e'

        // Deleting visual block removes 'b' and 'e' while keeping empty lines intact.
        run(&mut engine, &mut buf, &mut shared, "d");
        assert_eq!(buf.text, "ac\n\n\ndf");
        assert_eq!(engine.mode(), VimMode::Normal);
    }

    #[test]
    fn atomic_inline_chips_never_produce_corrupt_partial_fragments() {
        // Buffer: "Fix @src/main.rs please" where "@src/main.rs" is an atomic chip at 4..16.
        let mut engine = VimEngine::new();
        let mut shared = VimShared::new();

        // Direct expansion helper test
        let spans = vec![AtomicSpan::new(4..16)];
        assert_eq!(expand_for_atomic_spans(5..7, &spans), 4..16);
        assert_eq!(expand_for_atomic_spans(2..8, &spans), 2..16);
        assert_eq!(expand_for_atomic_spans(10..20, &spans), 4..20);
        assert_eq!(expand_for_atomic_spans(0..3, &spans), 0..3);

        // `x` on the start of an atomic chip deletes the entire chip atomically!
        let mut buf = StringBuffer::new("Fix @src/main.rs please").with_cursor(4).with_atomic_spans(spans.clone());
        run(&mut engine, &mut buf, &mut shared, "x");
        assert_eq!(buf.text, "Fix  please");
        assert!(buf.atomic.is_empty());

        // `dw` crossing partially into a chip removes the entire chip atomically!
        let mut buf2 = StringBuffer::new("Fix @src/main.rs please").with_cursor(4).with_atomic_spans(spans.clone());
        run(&mut engine, &mut buf2, &mut shared, "dw");
        assert!(!buf2.text.contains("main.rs"), "partial chip fragment remained: {:?}", buf2.text);
        assert!(!buf2.text.contains('@'), "partial chip fragment remained: {:?}", buf2.text);

        // Visual selection touching the start of a chip expands to cover the whole chip.
        let mut buf3 = StringBuffer::new("Fix @src/main.rs please").with_cursor(2).with_atomic_spans(spans);
        run(&mut engine, &mut buf3, &mut shared, "vll");
        assert_eq!(buf3.selections[0], 2..16);
    }

    #[test]
    fn stress_5000_randomized_keys_utf8_and_atomic_spans_zero_panics() {
        let mut engine = VimEngine::new();
        let initial = "fn greet() -> &'static str {\n    \"héllo 🌍 世界\"\n}\n\n// @chip_token here\nfoo(bar, baz)\n";
        let chip_start = initial.find("@chip_token").unwrap();
        let chip_end = chip_start + "@chip_token".len();
        let mut buf = StringBuffer::new(initial).with_visible_lines(0..6).with_atomic_spans(vec![AtomicSpan::new(chip_start..chip_end)]);
        let mut shared = VimShared::new();

        let palette: &[VimKey] = &[
            VimKey::char('h'),
            VimKey::char('j'),
            VimKey::char('k'),
            VimKey::char('l'),
            VimKey::char('w'),
            VimKey::char('W'),
            VimKey::char('b'),
            VimKey::char('B'),
            VimKey::char('e'),
            VimKey::char('E'),
            VimKey::char('0'),
            VimKey::char('^'),
            VimKey::char('$'),
            VimKey::char('g'),
            VimKey::char('G'),
            VimKey::char('{'),
            VimKey::char('}'),
            VimKey::char('%'),
            VimKey::char('H'),
            VimKey::char('M'),
            VimKey::char('L'),
            VimKey::char('f'),
            VimKey::char('F'),
            VimKey::char('t'),
            VimKey::char('T'),
            VimKey::char(';'),
            VimKey::char(','),
            VimKey::char('d'),
            VimKey::char('c'),
            VimKey::char('y'),
            VimKey::char('>'),
            VimKey::char('<'),
            VimKey::char('~'),
            VimKey::char('x'),
            VimKey::char('X'),
            VimKey::char('s'),
            VimKey::char('S'),
            VimKey::char('D'),
            VimKey::char('C'),
            VimKey::char('J'),
            VimKey::char('p'),
            VimKey::char('P'),
            VimKey::char('u'),
            VimKey::ctrl('r'),
            VimKey::char('.'),
            VimKey::char('i'),
            VimKey::char('I'),
            VimKey::char('a'),
            VimKey::char('A'),
            VimKey::char('o'),
            VimKey::char('O'),
            VimKey::char('r'),
            VimKey::char('R'),
            VimKey::char('v'),
            VimKey::char('V'),
            VimKey::ctrl('v'),
            VimKey::ctrl('d'),
            VimKey::ctrl('u'),
            VimKey::char('m'),
            VimKey::char('`'),
            VimKey::char('\''),
            VimKey::char('"'),
            VimKey::char('z'),
            VimKey::char('('),
            VimKey::char(')'),
            VimKey::char('2'),
            VimKey::char('3'),
            VimKey::char('é'),
            VimKey::char('🚀'),
            VimKey::escape(),
            VimKey::enter(),
            VimKey::backspace(),
        ];

        // Deterministic LCG PRNG (no external rng crate needed).
        let mut seed: u64 = 0x5EED_CAFE_BABE_1234;
        for step in 0..5_000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let idx = ((seed >> 33) as usize) % palette.len();
            let key = palette[idx];
            let (res, mut effects) = engine.feed_key(key, &buf, &mut shared);
            if res == FeedResult::Unhandled
                && engine.mode() == VimMode::Insert
                && let VimKeyCode::Char(c) = key.code
            {
                let cur = buf.cursor();
                let s = c.to_string();
                let next = cur + s.len();
                effects.push(VimEffect::Edit { range: cur..cur, text: s });
                effects.push(VimEffect::SetSelections {
                    selections: crate::effects::one_range(next..next),
                    preferred_column: None,
                    preserve_zero_width: false,
                });
            }
            buf.apply_effects(&effects);

            // Invariants after every single keystroke:
            assert!(buf.text.is_char_boundary(buf.cursor()), "invalid UTF-8 cursor at step {step}");
            for sel in &buf.selections {
                assert!(sel.start <= buf.text.len() && buf.text.is_char_boundary(sel.start), "bad sel start at step {step}");
                assert!(sel.end <= buf.text.len() && buf.text.is_char_boundary(sel.end), "bad sel end at step {step}");
            }
            for span in &buf.atomic {
                assert!(span.range.start <= span.range.end && span.range.end <= buf.text.len(), "bad atomic span at step {step}");
                assert!(buf.text.is_char_boundary(span.range.start) && buf.text.is_char_boundary(span.range.end));
            }
            // Keep buffer bounded so 5,000 random inserts/pastes stay fast.
            if buf.text.len() > 4_096 {
                buf = StringBuffer::new(initial).with_visible_lines(0..6).with_atomic_spans(vec![AtomicSpan::new(chip_start..chip_end)]);
                let eff = engine.normal_before(&buf);
                buf.apply_effects(&eff);
            }
        }
    }

    #[test]
    fn replace_char_and_toggle_case_keep_utf8_boundaries_and_crlf_dd_cc_preserve_endings() {
        // `2r🚀` on `"ab🎉"` must compute preferred_column from char col without slicing pre-edit emoji.
        let mut engine = VimEngine::new();
        let mut buf = StringBuffer::new("ab🎉");
        let mut shared = VimShared::new();
        run(&mut engine, &mut buf, &mut shared, "2r🚀");
        assert_eq!(buf.text, "🚀🚀🎉");
        assert!(buf.text.is_char_boundary(buf.cursor()));
        assert_eq!(buf.cursor(), "🚀".len());
        assert_eq!(buf.preferred_column(), Some(1));

        // `~` on `"İa"` (where `'İ'.to_lowercase()` expands from 2 bytes to 3 bytes `"i\u{0307}"`)
        // must land on `'a'` (valid post-edit boundary) without panicking.
        let mut engine = VimEngine::new();
        let mut buf = StringBuffer::new("İa");
        let mut shared = VimShared::new();
        run(&mut engine, &mut buf, &mut shared, "~");
        assert_eq!(buf.text, "i\u{0307}a");
        assert!(buf.text.is_char_boundary(buf.cursor()));
        assert_eq!(&buf.text[buf.cursor()..], "a");

        // `~` on `"İ"` at end of line lands cleanly on the last char of the expanded text.
        let mut engine = VimEngine::new();
        let mut buf = StringBuffer::new("İ");
        let mut shared = VimShared::new();
        run(&mut engine, &mut buf, &mut shared, "~");
        assert_eq!(buf.text, "i\u{0307}");
        assert!(buf.text.is_char_boundary(buf.cursor()));

        // `dd` on the last line of a CRLF buffer removes `\r\n` together (no stray `\r`).
        let mut engine = VimEngine::new();
        let mut buf = StringBuffer::new("one\r\ntwo");
        let mut shared = VimShared::new();
        run(&mut engine, &mut buf, &mut shared, "jdd");
        assert_eq!(buf.text, "one");

        // `cc` on a CRLF line preserves `\r\n` instead of dropping `\r`.
        let mut engine = VimEngine::new();
        let mut buf = StringBuffer::new("  foo\r\nbar\r\n");
        let mut shared = VimShared::new();
        run(&mut engine, &mut buf, &mut shared, "cc");
        assert_eq!(engine.mode(), VimMode::Insert);
        assert_eq!(buf.text, "  \r\nbar\r\n");
        assert_eq!(buf.cursor(), 2);
    }

    #[test]
    fn shifted_punctuation_matches_user_mappings_and_prefix_overlay_and_undo_commit_work() {
        // 1. Shifted punctuation (`>`, `<`, `?`, `:`) normalizes `shift = false` like `VimKey::char`.
        for ch in ['>', '<', '?', ':'] {
            let ks =
                Keystroke { modifiers: Modifiers { shift: true, ..Modifiers::NONE }, key: ch.to_string(), key_char: Some(ch.to_string()) };
            let vk = VimKey::from_keystroke(&ks).unwrap();
            assert_eq!(vk, VimKey::char(ch), "shifted punctuation `{ch}` must match VimKey::char");
            assert!(!vk.modifiers.shift);
        }
        // Uppercase ASCII letters keep `shift = true`.
        let ks_upper =
            Keystroke { modifiers: Modifiers { shift: true, ..Modifiers::NONE }, key: "a".to_string(), key_char: Some("A".to_string()) };
        let vk_upper = VimKey::from_keystroke(&ks_upper).unwrap();
        assert_eq!(vk_upper, VimKey::char('A'));
        assert!(vk_upper.modifiers.shift);

        // 2. Insert-mode mapping that edits text AND exits Insert mode emits CommitUndoGroup after Edit.
        let mut engine = VimEngine::new();
        let mut buf = StringBuffer::new("hello");
        let mut shared = VimShared::new();
        shared.mappings.push(VimMapping::new(
            MappingMode::Insert,
            VimKey::parse_sequence("jk"),
            Rhs::Keys(VimKey::parse_sequence("!<Esc>")),
        ));
        let (_, enter_eff) = engine.feed_key(VimKey::char('i'), &buf, &mut shared);
        buf.apply_effects(&enter_eff);
        let (_, eff1) = engine.feed_key(VimKey::char('j'), &buf, &mut shared);
        buf.apply_effects(&eff1);
        let (_, eff2) = engine.feed_key(VimKey::char('k'), &buf, &mut shared);
        buf.apply_effects(&eff2);
        assert_eq!(engine.mode(), VimMode::Normal);
        assert_eq!(buf.text, "!hello");
        let edit_idx = eff2.iter().position(|e| matches!(e, VimEffect::Edit { .. })).expect("expected Edit");
        let commit_idx = eff2.iter().position(|e| matches!(e, VimEffect::CommitUndoGroup)).expect("expected CommitUndoGroup");
        assert!(commit_idx > edit_idx, "CommitUndoGroup must follow Edit: {eff2:?}");

        // 3. Mismatched map prefix (`g` mapped to `x` alongside `gaa` mapped to `l`):
        // pressing `g` then `x` flushes prefix `g` (deletes 'a') and replays `x` against the
        // updated overlay (deletes 'b'), NOT against the stale pre-prefix buffer!
        let mut engine = VimEngine::new();
        let mut buf = StringBuffer::new("abcd");
        let mut shared = VimShared::new();
        shared.mappings.push(VimMapping::new(MappingMode::Normal, VimKey::parse_sequence("g"), Rhs::Keys(VimKey::parse_sequence("x"))));
        shared.mappings.push(VimMapping::new(MappingMode::Normal, VimKey::parse_sequence("gaa"), Rhs::Keys(VimKey::parse_sequence("l"))));
        let (_, eff_g) = engine.feed_key(VimKey::char('g'), &buf, &mut shared);
        buf.apply_effects(&eff_g);
        let (_, eff_x) = engine.feed_key(VimKey::char('x'), &buf, &mut shared);
        buf.apply_effects(&eff_x);
        assert_eq!(buf.text, "cd", "tail `x` must operate on post-prefix overlay, deleting 'b'");

        // 4. Timeout with exact prefix + buffered rest (`g` then `a` buffered while waiting for `gaa`):
        // on timeout, prefix `g` deletes 'a' and rest `a` enters Insert after 'b' (not stale col 1!).
        let mut engine = VimEngine::new();
        let mut buf = StringBuffer::new("abcd");
        let (_, e1) = engine.feed_key(VimKey::char('g'), &buf, &mut shared);
        buf.apply_effects(&e1);
        let (_, e2) = engine.feed_key(VimKey::char('a'), &buf, &mut shared);
        buf.apply_effects(&e2);
        let mut timeout_eff = Vec::new();
        assert_eq!(engine.on_timeout(&buf, &mut shared, &mut timeout_eff), FeedResult::Handled);
        buf.apply_effects(&timeout_eff);
        assert_eq!(buf.text, "bcd");
        assert_eq!(engine.mode(), VimMode::Insert);
        assert_eq!(buf.cursor(), 1, "rest `a` should append after 'b' (offset 1 in \"bcd\")");
    }
}
