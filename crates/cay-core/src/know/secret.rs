//! The secret filter: what Cay never stores, whoever proposes it. It leans towards refusing.

/// Words that name a secret on their own, as said and in common misspellings.
const SECRET_WORDS: &[&str] = &[
    "password",
    "passwords",
    "passcode",
    "passwd",
    "pwd",
    "paasword",
    "pasword",
    "otp",
    "cvv",
    "cvc",
];
/// A "pin" is only a secret beside one of these: "pin the tab" and "pin code" are not.
const PIN_BEFORE: &[&str] = &[
    "my", "mera", "meri", "upi", "atm", "debit", "credit", "card", "bank",
];
/// A "code" is only a secret when it opens something, up to two words back: "the door code",
/// "darwaze ka code". "Pin code", "dress code" and "source code" are not.
const CODE_OPENS: &[&str] = &[
    "door", "darwaze", "darwaza", "gate", "lock", "locker", "safe", "tala", "tijori", "alarm",
    "access", "security",
];
const PIN_AFTER: &[&str] = &["is", "hai", "he", "number"];
/// Word pairs that announce a number Cay must not keep.
const SECRET_PAIRS: &[(&str, &str)] = &[
    ("card", "number"),
    ("card", "no"),
    ("aadhaar", "number"),
    ("aadhar", "number"),
    ("pan", "number"),
];

/// Whether `text` holds or announces a password, PIN, OTP, CVV, card, Aadhaar or PAN number.
pub fn looks_secret(text: &str) -> bool {
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    has_secret_word(&words) || words.iter().any(|w| is_pan(w)) || has_secret_digits(text)
}

fn has_secret_word(words: &[&str]) -> bool {
    words.iter().enumerate().any(|(i, w)| {
        // Hinglish puts a word between: "card ka pin".
        let back = &words[i.saturating_sub(2)..i];
        let after = words.get(i + 1).copied();
        SECRET_WORDS.contains(w)
            || (*w == "pin"
                && after != Some("code")
                && (back.iter().any(|b| PIN_BEFORE.contains(b))
                    || after.is_some_and(|a| {
                        PIN_AFTER.contains(&a) || a.bytes().all(|b| b.is_ascii_digit())
                    })))
            || (*w == "code" && back.iter().any(|b| CODE_OPENS.contains(b)))
            || after.is_some_and(|a| SECRET_PAIRS.contains(&(*w, a)))
    })
}

/// A PAN: five letters, four digits, one letter.
fn is_pan(word: &str) -> bool {
    let b = word.as_bytes();
    b.len() == 10
        && b[..5].iter().all(u8::is_ascii_alphabetic)
        && b[5..9].iter().all(u8::is_ascii_digit)
        && b[9].is_ascii_alphabetic()
}

/// Runs of digits, joined across single spaces or hyphens: twelve digits is an Aadhaar number, and
/// thirteen to nineteen that pass Luhn's check is a card.
fn has_secret_digits(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut digits: Vec<u32> = Vec::new();
    for (i, c) in chars.iter().enumerate() {
        if let Some(d) = c.to_digit(10).filter(|_| c.is_ascii()) {
            digits.push(d);
            continue;
        }
        let joins = matches!(c, ' ' | '-')
            && !digits.is_empty()
            && chars.get(i + 1).is_some_and(char::is_ascii_digit);
        if !joins {
            if run_is_secret(&digits) {
                return true;
            }
            digits.clear();
        }
    }
    run_is_secret(&digits)
}

fn run_is_secret(digits: &[u32]) -> bool {
    digits.len() == 12 || ((13..=19).contains(&digits.len()) && passes_luhn(digits))
}

fn passes_luhn(digits: &[u32]) -> bool {
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &d)| match (i % 2 == 1, d * 2) {
            (true, twice) if twice > 9 => twice - 9,
            (true, twice) => twice,
            (false, _) => d,
        })
        .sum();
    sum.is_multiple_of(10)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn secrets_are_caught_in_english_and_hinglish() {
        for text in [
            "my bank password is sample-river",
            "mera bank password sample-river hai",
            "my upi pin is 4321",
            "mera pin 4321 hai",
            "mere card ka pin sample hai",
            "the door code is sample",
            "darwaze ka code sample hai",
            "pin 4321",
            "the otp is 556677",
            "cvv 123",
            "my card number is coming",
            "card 4111 1111 1111 1111",
            "4111-1111-1111-1111",
            "aadhaar 1234 5678 9012",
            "my pan is ABCDE1234F",
        ] {
            assert!(looks_secret(text), "{text}");
        }
    }

    #[test]
    fn ordinary_statements_pass() {
        for text in [
            "prefers 3A on overnight trains",
            "pin the tab",
            "the dress code is formal",
            "the source code is on my laptop",
            "my pin code is 302001",
            "budget under 2000",
            "PNR 1234567890",
            "train 12127",
            "4111 1111 1111 1112",
            "call me at 9876543210",
            "Pan Card office is closed",
            "I prefer spinach",
        ] {
            assert!(!looks_secret(text), "{text}");
        }
    }

    fn luhn_check_digit(body: &[u32]) -> u32 {
        (0..10)
            .find(|c| {
                let mut all = body.to_vec();
                all.push(*c);
                passes_luhn(&all)
            })
            .unwrap()
    }

    proptest! {
        #[test]
        fn any_valid_card_number_is_caught_however_it_is_grouped(
            body in proptest::collection::vec(0u32..10, 12..18),
            sep in prop_oneof![Just(""), Just(" "), Just("-")],
        ) {
            let mut all = body.clone();
            all.push(luhn_check_digit(&body));
            let groups: Vec<String> = all.chunks(4)
                .map(|c| c.iter().map(u32::to_string).collect())
                .collect();
            let text = format!("my number {}", groups.join(sep));
            prop_assert!(looks_secret(&text), "{}", text);
        }

        #[test]
        fn a_pan_is_caught_in_any_case(pan in "[A-Za-z]{5}[0-9]{4}[A-Za-z]") {
            let text = format!("it is {pan} ok");
            prop_assert!(looks_secret(&text));
        }
    }
}
