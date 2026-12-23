//! Left context shared by learning and completion.
//! Adapted from `oh-my-pi` (`crates/predict/src/ngram/text.rs`, MIT License).

use crate::predict::prose::is_letter;

pub const BOS: &str = "<s>";
const MAX_GAP: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    None,
    Bos,
    Word,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Context {
    pub u: Slot,
    pub v: Slot,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Gap {
    Join,
    Stop,
    Break,
}

#[inline]
fn is_word_code(c: char) -> bool {
    c == '\'' || is_letter(c)
}

#[inline]
const fn is_soft_wrap(c: char) -> bool {
    matches!(c, '(' | ')' | '"' | '*' | '\u{201C}' | '\u{201D}' | '\u{2018}' | '\u{2019}')
}

fn classify_gap(gap: &str) -> Gap {
    let mut kind = Gap::Join;
    for c in gap.chars() {
        match c {
            ' ' | '\t' | ',' | ';' | '-' | '\u{2013}' | '\u{2014}' => {}
            '\n' | '.' | '!' | '?' | ':' => kind = Gap::Stop,
            c if is_soft_wrap(c) => {}
            _ => return Gap::Break,
        }
    }
    kind
}

fn gap_start(text: &str, end: usize) -> usize {
    let mut at = end;
    for (steps, (i, c)) in text[..end].char_indices().rev().enumerate() {
        if steps >= MAX_GAP || is_word_code(c) {
            break;
        }
        at = i;
    }
    at
}

fn word_ending_at(text: &str, end: usize, out: &mut String) -> Option<usize> {
    let mut start = end;
    for (i, c) in text[..end].char_indices().rev() {
        if !is_word_code(c) {
            break;
        }
        start = i;
    }
    if start == end {
        return None;
    }
    if let Some(before) = text[..start].chars().next_back()
        && !(matches!(before, ' ' | '\t' | '\n' | '-') || is_soft_wrap(before))
    {
        return None;
    }
    let word = &text[start..end];
    let bytes = word.as_bytes();
    if bytes
        .array_windows()
        .any(|[first, second]| first.is_ascii_lowercase() && second.is_ascii_uppercase())
    {
        return None;
    }
    out.clear();
    for c in word.chars() {
        out.extend(c.to_lowercase());
    }
    Some(start)
}

pub fn context_before(text: &str, end: usize, u: &mut String, v: &mut String) -> Context {
    let g1 = gap_start(text, end);
    if g1 == 0 {
        return Context { u: Slot::None, v: Slot::Bos };
    }
    match classify_gap(&text[g1..end]) {
        Gap::Break => return Context { u: Slot::None, v: Slot::None },
        Gap::Stop => return Context { u: Slot::None, v: Slot::Bos },
        Gap::Join => {}
    }
    let Some(prev) = word_ending_at(text, g1, v) else {
        return Context { u: Slot::None, v: Slot::None };
    };
    let g2 = gap_start(text, prev);
    if g2 == 0 {
        return Context { u: Slot::Bos, v: Slot::Word };
    }
    match classify_gap(&text[g2..prev]) {
        Gap::Break => Context { u: Slot::None, v: Slot::Word },
        Gap::Stop => Context { u: Slot::Bos, v: Slot::Word },
        Gap::Join => {
            let u_slot = if word_ending_at(text, g2, u).is_some() {
                Slot::Word
            } else {
                Slot::None
            };
            Context { u: u_slot, v: Slot::Word }
        }
    }
}

pub fn lowercase_into(text: &str, out: &mut String) {
    out.clear();
    for c in text.chars() {
        out.extend(c.to_lowercase());
    }
}

pub fn case_tail_into(surface: &str, out: &mut String) {
    out.clear();
    let mut chars = surface.chars();
    if let Some(first) = chars.next() {
        out.extend(first.to_lowercase());
        out.push_str(chars.as_str());
    }
}
