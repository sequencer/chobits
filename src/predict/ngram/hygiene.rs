//! Spelling-edit enumeration for vocabulary hygiene.
//! Adapted from `oh-my-pi` (`crates/predict/src/ngram/hygiene.rs`, MIT License).

const ALPHABET: std::ops::RangeInclusive<char> = 'a'..='z';

pub fn for_each_neighbour(
    word: &str,
    chars: &mut Vec<char>,
    buf: &mut String,
    mut visit: impl FnMut(&str),
) {
    chars.clear();
    chars.extend(word.chars());
    let n = chars.len();
    let emit = |buf: &mut String, parts: &[&[char]], visit: &mut dyn FnMut(&str)| {
        buf.clear();
        for part in parts {
            buf.extend(part.iter());
        }
        visit(buf);
    };
    for i in 0..n.saturating_sub(1) {
        let (c, next) = (chars[i], chars[i + 1]);
        if i > 0 && c != '\'' {
            emit(buf, &[&chars[..i], &chars[i + 1..]], &mut visit);
        }
        if c != next && c != '\'' && next != '\'' {
            emit(buf, &[&chars[..i], &[next, c], &chars[i + 2..]], &mut visit);
        }
    }
    for i in 1..n.saturating_sub(1) {
        if chars[i] == '\'' {
            continue;
        }
        for letter in ALPHABET {
            if letter != chars[i] {
                emit(buf, &[&chars[..i], &[letter], &chars[i + 1..]], &mut visit);
            }
        }
    }
    for i in 1..n {
        for letter in ALPHABET {
            emit(buf, &[&chars[..i], &[letter], &chars[i..]], &mut visit);
        }
    }
}

pub fn for_each_slip(
    word: &str,
    chars: &mut Vec<char>,
    buf: &mut String,
    mut visit: impl FnMut(&str),
) {
    chars.clear();
    chars.extend(word.chars());
    let n = chars.len();
    let mut emit = |parts: &[&[char]]| {
        buf.clear();
        for part in parts {
            buf.extend(part.iter());
        }
        visit(buf);
    };
    for i in 0..n.saturating_sub(1) {
        let (c, next) = (chars[i], chars[i + 1]);
        if c != next && c != '\'' && next != '\'' {
            emit(&[&chars[..i], &[next, c], &chars[i + 2..]]);
        }
        if c == next && i > 0 && i + 2 < n {
            emit(&[&chars[..i], &chars[i + 1..]]);
        }
    }
    for i in 1..n.saturating_sub(1) {
        if chars[i] != '\'' {
            emit(&[&chars[..=i], &chars[i..]]);
        }
    }
}
