//! The ID and passcode people read to each other.

use std::fmt::Write;

const PASSCODE_DIGITS: usize = 4;
pub const ID_DIGITS: usize = 9;

fn random_byte() -> u8 {
    let mut byte = [0];
    getrandom::fill(&mut byte).expect("the OS random source failed");
    byte[0]
}

/// A new computer ID: nine digits, not starting with zero.
pub fn generate_id() -> String {
    let mut id = String::with_capacity(ID_DIGITS);
    while id.len() < ID_DIGITS {
        // Rejecting 250..=255 keeps every digit equally likely.
        let byte = random_byte();
        if byte >= 250 {
            continue;
        }
        let digit = byte % 10;
        if !(id.is_empty() && digit == 0) {
            id.push(char::from(b'0' + digit));
        }
    }
    id
}

/// A new passcode: four digits, like `4071`. That's only 10,000 possibilities, so it
/// relies on guesses being impossible to test offline, on the host limiting them, and
/// on the host having to accept even a correct one.
pub fn generate_passcode() -> String {
    let mut code = String::with_capacity(PASSCODE_DIGITS);
    while code.len() < PASSCODE_DIGITS {
        // Rejecting 250..=255 keeps every digit equally likely.
        let byte = random_byte();
        if byte < 250 {
            code.push(char::from(b'0' + byte % 10));
        }
    }
    code
}

/// `123456789` as `123 456 789`.
pub fn format_id(id: &str) -> String {
    let mut out = String::with_capacity(id.len() + 2);
    for (i, c) in id.chars().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(' ');
        }
        let _ = out.write_char(c);
    }
    out
}

/// Read an ID as typed, ignoring spaces and dashes. `None` if it isn't valid.
pub fn normalize_id(typed: &str) -> Option<String> {
    let id: String = typed
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    (id.len() == ID_DIGITS && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

/// A passcode in the form both sides compare: no spaces or dashes, upper case.
pub fn normalize_passcode(typed: &str) -> String {
    typed
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_nine_digits_not_starting_with_zero() {
        for _ in 0..200 {
            let id = generate_id();
            assert_eq!(id.len(), ID_DIGITS);
            assert!(id.bytes().all(|b| b.is_ascii_digit()));
            assert!(!id.starts_with('0'));
        }
    }

    #[test]
    fn passcodes_are_four_digits() {
        for _ in 0..200 {
            let code = generate_passcode();
            assert_eq!(code.len(), PASSCODE_DIGITS);
            assert!(code.bytes().all(|b| b.is_ascii_digit()), "{code}");
        }
    }

    #[test]
    fn every_digit_appears_in_every_position() {
        let mut seen = [[false; 10]; PASSCODE_DIGITS];
        for _ in 0..5000 {
            for (position, digit) in generate_passcode().bytes().enumerate() {
                seen[position][usize::from(digit - b'0')] = true;
            }
        }
        assert!(seen.iter().flatten().all(|&found| found));
    }

    #[test]
    fn generated_ids_differ() {
        assert_ne!(generate_id(), generate_id());
    }

    #[test]
    fn ids_format_and_parse_as_people_type_them() {
        assert_eq!(format_id("123456789"), "123 456 789");
        for typed in ["123456789", "123 456 789", " 123-456-789 "] {
            assert_eq!(normalize_id(typed).as_deref(), Some("123456789"));
        }
        for bad in ["", "12345678", "1234567890", "12345678a"] {
            assert_eq!(normalize_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn passcodes_forgive_case_and_punctuation() {
        assert_eq!(normalize_passcode("k7qm-3xnp"), "K7QM3XNP");
        assert_eq!(normalize_passcode(" K7QM 3XNP "), "K7QM3XNP");
    }
}
