//! The navigation of a form: the next field, the next choice and the keys for
//! them. Each form has its own fields and values. [`super::view`] draws the
//! rows of each form with the same functions too.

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

#[cfg(test)]
mod tests {
    use super::*;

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
