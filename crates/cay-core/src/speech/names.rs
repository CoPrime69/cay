//! App names and English command words that a cloud transcript writes in Devanagari, put back as they
//! are spelled in English. The speech worker spells by sound, so "क्रोम" would come out as "crome",
//! which no rule and no app is called.

/// Written without the nukta, which transcripts add and leave out.
#[rustfmt::skip]
const WORDS: &[(&str, &str)] = &[
    ("नोशन", "Notion"),
    ("डिस्कॉर्ड", "Discord"), ("डिस्कोर्ड", "Discord"),
    ("स्टीम", "Steam"),
    ("क्रोम", "Chrome"),
    ("व्हाट्सएप", "WhatsApp"), ("व्हाट्सऐप", "WhatsApp"), ("व्हाट्सअप", "WhatsApp"),
    ("वॉट्सऐप", "WhatsApp"), ("वॉट्सएप", "WhatsApp"), ("वॉट्सअप", "WhatsApp"),
    ("इंस्टाग्राम", "Instagram"), ("इंस्टा", "Insta"),
    ("जीमेल", "Gmail"),
    ("स्पॉटिफाई", "Spotify"), ("स्पॉटीफाई", "Spotify"), ("स्पोटिफाई", "Spotify"),
    ("यूट्यूब", "YouTube"), ("युट्यूब", "YouTube"),
    ("गिटहब", "GitHub"),
    ("वनड्राइव", "OneDrive"),
    ("नोटपैड", "Notepad"),
    ("टर्मिनल", "terminal"),
    ("विंडोज", "Windows"),
    ("डाउनलोड", "download"), ("डाउनलोड्स", "Downloads"),
    ("डॉक्यूमेंट", "document"), ("डॉक्यूमेंट्स", "Documents"),
    ("डेस्कटॉप", "desktop"),
    ("ओपन", "open"), ("क्लोज", "close"), ("प्ले", "play"), ("पॉज", "pause"),
    ("म्यूट", "mute"), ("अनम्यूट", "unmute"),
    ("वॉल्यूम", "volume"), ("ब्राइटनेस", "brightness"),
    ("वाईफाई", "wifi"), ("वाइफाइ", "wifi"), ("वाईफाय", "wifi"),
    ("ब्लूटूथ", "bluetooth"),
    ("स्क्रीन", "screen"), ("स्क्रीनशॉट", "screenshot"), ("लैपटॉप", "laptop"),
    ("कैलेंडर", "calendar"), ("कैलेन्डर", "calendar"),
    ("मीटिंग", "meeting"), ("मैसेज", "message"), ("मेल", "mail"), ("ईमेल", "email"),
    ("फोल्डर", "folder"), ("फाइल", "file"), ("प्रोजेक्ट", "project"), ("जिप", "zip"),
    ("टैब", "tab"), ("सर्च", "search"), ("वीडियो", "video"), ("रील", "reel"),
];

/// Puts back the words above and leaves every other one, in either script, as it was. A danda becomes a
/// full stop, so text with no Hindi word left needs no romanising.
pub fn english_words(text: &str) -> String {
    text.replace(['।', '॥'], ".")
        .split_inclusive(|c: char| c.is_whitespace())
        .map(|piece| {
            let word = piece.trim_matches(|c: char| c.is_whitespace() || c.is_ascii_punctuation());
            match known(word) {
                Some(english) => piece.replacen(word, english, 1),
                None => piece.to_owned(),
            }
        })
        .collect()
}

fn known(word: &str) -> Option<&'static str> {
    const NUKTA: char = '\u{093c}';
    let plain: String = word
        .chars()
        .filter(|c| !matches!(c, &NUKTA | '-'))
        .map(|c| match c {
            '\u{095b}' => 'ज',
            '\u{095e}' => 'फ',
            c => c,
        })
        .collect();
    let (_, english) = WORDS.iter().find(|(d, _)| *d == plain)?;
    Some(english)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_command_words_come_back_in_english_and_the_rest_stays() {
        for (from, to) in [
            ("क्रोम बंद करो।", "Chrome बंद करो."),
            ("Discord म्यूट करो।", "Discord mute करो."),
            ("अभी वाई-फ़ाई बंद करो।", "अभी wifi बंद करो."),
            ("प्रोजेक्ट A का ज़िप बनाओ।", "project A का zip बनाओ."),
            ("\u{95b}िप", "zip"),
            ("नोटपैड।", "Notepad."),
            ("open Chrome, please", "open Chrome, please"),
            ("", ""),
        ] {
            assert_eq!(english_words(from), to);
        }
    }

    #[test]
    fn the_list_has_no_nukta_and_no_word_twice() {
        for (i, (word, _)) in WORDS.iter().enumerate() {
            assert!(
                !word.contains(['\u{93c}', '\u{95b}', '\u{95e}', '-']),
                "{word}"
            );
            assert!(WORDS[..i].iter().all(|(w, _)| w != word), "{word}");
        }
    }
}
