//! The keys that the windows share: the next field and the next choice of a
//! form, the answer to a question, and the scroll of a text. Each window has its
//! own fields and values. [`super::view`] draws the rows of each form with the
//! same functions too.

use crossterm::event::KeyCode;

/// The index after `index` in a list of `count` items, or the one before it.
/// The order wraps around. An empty list gives 0.
pub fn cycle(index: usize, count: usize, forward: bool) -> usize {
    let count = count.max(1);
    (index + if forward { 1 } else { count - 1 }) % count
}

/// The field after `field` in `fields`, or the one before it. A field that the
/// form does not show now counts as the first one.
pub fn next_field<T: Copy + PartialEq>(fields: &[T], field: T, forward: bool) -> T {
    let index = fields.iter().position(|f| *f == field).unwrap_or(0);
    let next = fields.get(cycle(index, fields.len(), forward));
    next.copied().unwrap_or(field)
}

/// `Some(true)` for a key that selects the next field, `Some(false)` for one
/// that selects the previous field.
pub fn field_key(code: KeyCode) -> Option<bool> {
    match code {
        KeyCode::Tab | KeyCode::Down => Some(true),
        KeyCode::BackTab | KeyCode::Up => Some(false),
        _ => None,
    }
}

/// `Some(true)` for a key that selects the next choice of a field without a
/// text, `Some(false)` for one that selects the previous choice.
pub fn choice_key(code: KeyCode) -> Option<bool> {
    match code {
        KeyCode::Right | KeyCode::Char('l' | 'j' | ' ') => Some(true),
        KeyCode::Left | KeyCode::Char('h' | 'k') => Some(false),
        _ => None,
    }
}

/// `Some(true)` for a yes, `Some(false)` for a no. `Enter` is a yes too. A
/// question that permits more than one local change does not use it.
pub fn answer_key(code: KeyCode) -> Option<bool> {
    match code {
        KeyCode::Char('y' | 'Y') | KeyCode::Enter => Some(true),
        KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => Some(false),
        _ => None,
    }
}

/// The first visible line of a text after a scroll key. `page` is the step of
/// the page keys, and `last` the largest first line. `None`: another key.
pub fn scroll_key(code: KeyCode, scroll: usize, page: usize, last: usize) -> Option<usize> {
    // On a larger screen, the last position can be smaller than before.
    let scroll = scroll.min(last);
    let next = match code {
        KeyCode::Down | KeyCode::Char('j') => scroll + 1,
        KeyCode::Up | KeyCode::Char('k') => scroll.saturating_sub(1),
        KeyCode::PageDown => scroll + page,
        KeyCode::PageUp => scroll.saturating_sub(page),
        KeyCode::Home | KeyCode::Char('g') => 0,
        KeyCode::End | KeyCode::Char('G') => last,
        _ => return None,
    };
    Some(next.min(last))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scroll_stays_in_the_text_and_another_key_is_none() {
        let to = |code, scroll| scroll_key(code, scroll, 5, 8);
        assert_eq!(to(KeyCode::Char('j'), 8), Some(8));
        assert_eq!(to(KeyCode::Up, 20), Some(7), "the text is shorter now");
        assert_eq!(
            [to(KeyCode::PageDown, 1), to(KeyCode::PageUp, 1)],
            [Some(6), Some(0)]
        );
        assert_eq!(
            [to(KeyCode::End, 0), to(KeyCode::Char('g'), 4)],
            [Some(8), Some(0)]
        );
        assert_eq!(to(KeyCode::Char('x'), 4), None);
    }

    #[test]
    fn a_question_has_the_same_answers_in_each_dialog() {
        assert_eq!(answer_key(KeyCode::Enter), Some(true));
        assert_eq!(answer_key(KeyCode::Char('q')), Some(false));
        assert_eq!(answer_key(KeyCode::Char('x')), None);
    }

    #[test]
    fn the_order_of_the_fields_and_the_choices_wraps_around() {
        assert_eq!([cycle(2, 3, true), cycle(0, 3, false)], [0, 2]);
        assert_eq!([cycle(0, 0, true), cycle(0, 0, false)], [0, 0]);
        let fields = ['a', 'b', 'c'];
        assert_eq!(next_field(&fields, 'c', true), 'a');
        assert_eq!(next_field(&fields, 'a', false), 'c');
        // A hidden field counts as the first one.
        assert_eq!(next_field(&fields, 'x', true), 'b');
        assert_eq!(next_field(&[], 'x', true), 'x');
    }
}
