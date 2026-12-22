//! The secret filter: what Cay never stores, whoever proposes it. It leans towards refusing.

/// Words that name a secret on their own, as said and in common misspellings.
const SECRET_WORDS: &[&str] = &[
    "password",
    "passwords",
    "passcode",
    "passphrase",
    "passkey",
    "passwd",
    "passwrd",
    "paswd",
    "pwd",
    "paasword",
    "pasword",
    "mpin",
    "tpin",
    "otp",
    "cvv",
    "cvc",
];
/// The same in Devanagari, which a transcript can still hold. Matched inside the text, since a
/// virama would split the word.
const SECRET_DEVANAGARI: &[&str] = &[
    "\u{92a}\u{93e}\u{938}\u{935}\u{930}\u{94d}\u{921}",
    "\u{913}\u{91f}\u{940}\u{92a}\u{940}",
    "\u{938}\u{940}\u{935}\u{940}\u{935}\u{940}",
];
/// A "pin" is only a secret beside one of these: "pin the tab" and "pin code" are not.
const PIN_BEFORE: &[&str] = &[
    "my", "mera", "meri", "upi", "atm", "debit", "credit", "card", "bank", "phone", "mobile",
    "laptop", "sim", "locker", "door", "login",
];
/// A "pass" is a password only right after one of these and before "is": "my pass is ...", but not
/// "pass the salt" or "my bus pass is in the drawer".
const PASS_BEFORE: &[&str] = &[
    "my", "mera", "meri", "wifi", "login", "account", "email", "gmail", "bank",
];
/// A "code" or "combination" is only a secret when it opens something, up to two words back: "the
/// door code", "darwaze ka code". "Pin code", "dress code" and "source code" are not.
const CODE_OPENS: &[&str] = &[
    "door",
    "darwaze",
    "darwaza",
    "gate",
    "lock",
    "locker",
    "safe",
    "tala",
    "tijori",
    "alarm",
    "access",
    "security",
    "verification",
    "login",
    "auth",
    "recovery",
    "backup",
];
const PIN_AFTER: &[&str] = &["is", "hai", "he", "number"];
/// Word pairs that announce a number Cay must not keep.
const SECRET_PAIRS: &[(&str, &str)] = &[
    ("card", "number"),
    ("card", "no"),
    ("aadhaar", "number"),
    ("aadhar", "number"),
    ("pan", "number"),
    ("account", "number"),
    ("account", "no"),
    ("recovery", "phrase"),
    ("seed", "phrase"),
    ("api", "key"),
    ("secret", "key"),
    ("security", "answer"),
];

/// Whether `text` holds or announces a password, PIN, OTP, CVV, card, Aadhaar or PAN number.
pub fn looks_secret(text: &str) -> bool {
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    has_secret_word(&words)
        || SECRET_DEVANAGARI.iter().any(|w| lower.contains(w))
        || words.iter().any(|w| is_pan(w))
        || has_secret_digits(text)
}

/// Whether a word has the shape of a code though nothing says so: six characters or more mixing
/// letters and digits, or four to eight digits, however hyphenated, that are not a year. It catches
/// what no list of words can, and it also catches a number plate or a time, so it asks and never
/// refuses.
pub fn looks_like_code(text: &str) -> bool {
    text.split_whitespace().any(|word| {
        let w = word.trim_matches(|c: char| c.is_ascii_punctuation());
        let digits = w.bytes().filter(u8::is_ascii_digit).count();
        let mixed = digits > 0 && w.chars().count() >= 6 && w.chars().any(char::is_alphabetic);
        let number = (4..=8).contains(&digits)
            && w.bytes().all(|b| b.is_ascii_digit() || b == b'-')
            && !(w.len() == 4 && (w.starts_with("19") || w.starts_with("20")));
        mixed || number
    })
}

/// Whether text may hold a one-time code: a bare number of four to eight digits, or nothing but one word
/// that looks like a code. A word with digits among others is mostly a name, such as a course or a file.
pub fn may_hold_code(text: &str) -> bool {
    let mut words = text.split_whitespace().filter(|w| !w.contains('@'));
    let bare = |w: &str| looks_like_code(w) && !w.contains(char::is_alphabetic);
    match (words.next(), words.next()) {
        (Some(only), None) => looks_like_code(only),
        _ => text.split_whitespace().any(bare),
    }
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
            || (*w == "pass"
                && after.is_some_and(|a| PIN_AFTER.contains(&a))
                && back.last().is_some_and(|b| PASS_BEFORE.contains(b)))
            || (matches!(*w, "code" | "combination") && back.iter().any(|b| CODE_OPENS.contains(b)))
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
    fn the_phrasings_a_list_of_words_first_missed_are_caught() {
        for text in [
            "my mpin is 4321",
            "tpin 4321",
            "phone ka pin sample hai",
            "the verification code is 556677",
            "login code 556677",
            "the locker combination is 12 34 56",
            "my pass is sample-river",
            "wifi pass hai sample-river",
            "the passphrase is sample river",
            "my recovery phrase is sample words",
            "my api key is sample",
            "mera account number batata hu",
            "मेरा पासवर्ड sample है",
            "ओटीपी 556677",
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
            "pass the salt",
            "my bus pass is in the drawer",
            "the combination of both works",
            "the area code is 0141",
        ] {
            assert!(!looks_secret(text), "{text}");
        }
    }

    #[test]
    fn a_bare_number_may_be_a_code_but_a_name_with_digits_is_not() {
        for text in ["482913", "it says 48-29-13", "a7f9k2"] {
            assert!(may_hold_code(text), "{text}");
        }
        for text in [
            "open the csl7360 notes",
            "b23cm1056@example.com",
            "the 2026 one",
            "the last 3 days",
            "Rahul Verma",
            "",
        ] {
            assert!(!may_hold_code(text), "{text}");
        }
    }

    #[test]
    fn a_word_shaped_like_a_code_is_told_from_ordinary_words() {
        for text in [
            "the thing is hunter2x",
            "it opens with 8421",
            "use 12-34-56 on it",
            "Tr0ub4dor",
            "(abc123).",
        ] {
            assert!(looks_like_code(text), "{text}");
        }
        for text in [
            "prefers 3A on overnight trains",
            "quiet coaches help",
            "the exam is in 2027",
            "call me at 9876543210",
            "sample-river",
            "B2",
            "",
        ] {
            assert!(!looks_like_code(text), "{text}");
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
