//! What someone says to Cay that asks for nothing: a greeting, thanks, "what can you do". Only these
//! whole lines count, so a command that starts with one is still a command.

use crate::strings;

/// The line to answer with, by its string.
pub(super) fn answer(text: &str) -> Option<&'static str> {
    let words: Vec<String> = text
        .to_lowercase()
        .replace(['\'', '\u{2019}'], "")
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect();
    let said = words.join(" ");
    // "Hello Cay", as it is called and as speech spells it.
    let said = ["cay", "kay", "k", "there"]
        .iter()
        .find_map(|name| said.strip_suffix(name)?.strip_suffix(' '))
        .unwrap_or(&said);
    Some(match said {
        "hello" | "hello hello" | "hi" | "hii" | "hey" | "helo" | "hallo" | "good morning"
        | "good afternoon" | "good evening" => strings::TALK_HELLO,
        "namaste" | "namaskar" | "hello ji" | "kaise ho" | "kaisa hai" | "kya haal hai" => {
            strings::TALK_HELLO_HINGLISH
        }
        "how are you" | "how are you doing" | "whats up" | "what is up" | "sup" => {
            strings::TALK_HOW
        }
        "thanks" | "thank you" | "thanks a lot" | "thank you so much" | "thank you very much" => {
            strings::TALK_THANKS
        }
        "shukriya" | "dhanyavaad" | "dhanyawad" => strings::TALK_THANKS_HINGLISH,
        "who are you" | "what are you" | "what can you do" | "what do you do" | "help" => {
            strings::TALK_WHO
        }
        "tum kaun ho" | "aap kaun ho" | "tum kya kar sakte ho" | "kya kar sakte ho" => {
            strings::TALK_WHO_HINGLISH
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_greeting_is_answered_in_the_language_it_came_in() {
        for (said, line) in [
            ("Hello.", strings::TALK_HELLO),
            ("hey, Cay!", strings::TALK_HELLO),
            ("hi there", strings::TALK_HELLO),
            ("Namaste", strings::TALK_HELLO_HINGLISH),
            ("What's up?", strings::TALK_HOW),
            ("thank you", strings::TALK_THANKS),
            ("shukriya", strings::TALK_THANKS_HINGLISH),
            ("what can you do?", strings::TALK_WHO),
        ] {
            assert_eq!(answer(said), Some(line), "{said}");
        }
    }

    #[test]
    fn a_command_that_greets_first_is_still_a_command() {
        for said in [
            "",
            "there",
            "hello, open notepad",
            "type hello",
            "thanks, now close it",
        ] {
            assert_eq!(answer(said), None, "{said}");
        }
    }
}
