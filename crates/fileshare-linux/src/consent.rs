//! Who this end will link with, and which files it will take.
//!
//! The engine no longer trusts a device it has never seen, and no longer writes a file nobody
//! accepted. Both questions land here. A person answers them on the terminal; a script answers
//! them up front with flags; and with neither, the answer is no.

use std::io::{BufRead, IsTerminal, Write};

use ffsp_protocol::device::DeviceId;
use ffsp_protocol::link::VerificationCode;

/// What to do when a device this machine has never linked with asks to link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LinkTrust {
    /// Show the verification code and ask on the terminal. With no terminal, refuse.
    Ask,
    /// Link only with this one device, without asking.
    Expect(DeviceId),
    /// Link with any new device, without asking. Only for a bench where nothing else can reach
    /// this machine.
    AnyNew,
}

/// What to do when the linked device offers a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OfferConsent {
    /// Ask on the terminal. With no terminal, decline.
    Ask,
    /// Take every offer, without asking.
    Always,
}

/// Something that can put a yes-or-no question to a person.
pub(crate) trait Asker: std::fmt::Debug {
    fn ask(&mut self, question: &str) -> bool;
}

/// Asks on the controlling terminal, and says no when there is none.
#[derive(Debug, Default)]
pub(crate) struct Terminal;

impl Asker for Terminal {
    fn ask(&mut self, question: &str) -> bool {
        let stdin = std::io::stdin();
        if !stdin.is_terminal() {
            eprintln!("{question}\n  no terminal to answer on, so the answer is no");
            return false;
        }
        // The question blocks this worker thread until someone answers; tell the runtime so it
        // can move other work off it.
        tokio::task::block_in_place(|| {
            eprint!("{question} [y/N] ");
            let _ = std::io::stderr().flush();
            let mut line = String::new();
            if stdin.lock().read_line(&mut line).is_err() {
                return false;
            }
            is_yes(&line)
        })
    }
}

fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// The whole device id, which is what `--expect` takes.
pub(crate) fn full_id(device: &DeviceId) -> String {
    device
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Reads a device id as [`full_id`] prints it.
pub(crate) fn parse_device_id(text: &str) -> Result<DeviceId, String> {
    let text = text.trim();
    if text.len() != DeviceId::LEN * 2 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!(
            "a device id is {} hex digits, as `fileshare-linux` prints it when a device links",
            DeviceId::LEN * 2
        ));
    }
    let mut bytes = [0u8; DeviceId::LEN];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16)
            .map_err(|error| error.to_string())?;
    }
    Ok(DeviceId::from_bytes(bytes))
}

/// Whether to link with a device this machine has never seen.
pub(crate) fn decide_link(
    trust: &LinkTrust,
    device: &DeviceId,
    code: &VerificationCode,
    asker: &mut dyn Asker,
) -> bool {
    match trust {
        LinkTrust::Expect(expected) => {
            if expected != device {
                eprintln!(
                    "refusing device {}: it is not the one given with --expect",
                    full_id(device)
                );
            }
            expected == device
        }
        LinkTrust::AnyNew => {
            eprintln!(
                "linking with new device {} (code {code}) because of --trust-new-devices",
                full_id(device)
            );
            true
        }
        LinkTrust::Ask => asker.ask(&format!(
            "A device this computer has never linked with wants to link.\n  \
             device: {}\n  code:   {code}\n\
             Check that the phone shows the same code. Link with it?",
            full_id(device)
        )),
    }
}

/// Whether to take a file the linked device offers.
pub(crate) fn decide_offer(
    consent: OfferConsent,
    names: &[&str],
    bytes: u64,
    asker: &mut dyn Asker,
) -> bool {
    match consent {
        OfferConsent::Always => true,
        OfferConsent::Ask => asker.ask(&format!(
            "The phone wants to send {} ({bytes} bytes). Accept?",
            describe_names(names)
        )),
    }
}

fn describe_names(names: &[&str]) -> String {
    let shown: Vec<String> = names
        .iter()
        .take(3)
        .map(|name| format!("{:?}", printable(name)))
        .collect();
    match names.len() {
        0 => "nothing".to_owned(),
        count if count > 3 => format!("{} and {} more", shown.join(", "), count - 3),
        _ => shown.join(", "),
    }
}

/// A name with anything that could move the cursor or recolour the terminal taken out.
fn printable(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_control() || is_bidi_control(character) {
                '?'
            } else {
                character
            }
        })
        .take(120)
        .collect()
}

fn is_bidi_control(character: char) -> bool {
    matches!(character, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers every question the same way, and remembers that it was asked.
    #[derive(Debug)]
    struct Scripted {
        answer: bool,
        asked: Vec<String>,
    }

    impl Scripted {
        fn answering(answer: bool) -> Self {
            Self {
                answer,
                asked: Vec::new(),
            }
        }
    }

    impl Asker for Scripted {
        fn ask(&mut self, question: &str) -> bool {
            self.asked.push(question.to_owned());
            self.answer
        }
    }

    fn device(byte: u8) -> DeviceId {
        DeviceId::from_bytes([byte; DeviceId::LEN])
    }

    fn code() -> VerificationCode {
        VerificationCode::from_transcript(&[7; 32])
    }

    #[test]
    fn a_device_id_survives_printing_and_reading() {
        let id = DeviceId::from_public_key(&[3; 32]);
        assert_eq!(parse_device_id(&full_id(&id)), Ok(id));
        assert_eq!(parse_device_id(&format!("  {}\n", full_id(&id))), Ok(id));
    }

    #[test]
    fn a_short_or_malformed_device_id_is_refused() {
        let id = full_id(&device(1));
        assert!(parse_device_id(&id[..8]).is_err());
        assert!(parse_device_id(&format!("{}zz", &id[..62])).is_err());
        assert!(parse_device_id("").is_err());
    }

    #[test]
    fn asking_shows_the_code_and_the_whole_device_id() {
        let mut asker = Scripted::answering(true);
        assert!(decide_link(
            &LinkTrust::Ask,
            &device(9),
            &code(),
            &mut asker
        ));
        let question = asker.asked.first().map_or("", String::as_str);
        assert!(question.contains(&code().to_string()));
        assert!(question.contains(&full_id(&device(9))));
    }

    #[test]
    fn a_no_refuses_the_link() {
        let mut asker = Scripted::answering(false);
        assert!(!decide_link(
            &LinkTrust::Ask,
            &device(9),
            &code(),
            &mut asker
        ));
    }

    #[test]
    fn an_expected_device_links_without_asking_and_any_other_is_refused() {
        let mut asker = Scripted::answering(true);
        let trust = LinkTrust::Expect(device(1));
        assert!(decide_link(&trust, &device(1), &code(), &mut asker));
        assert!(!decide_link(&trust, &device(2), &code(), &mut asker));
        assert!(asker.asked.is_empty());
    }

    #[test]
    fn an_offer_is_asked_about_unless_told_to_take_everything() {
        let mut asker = Scripted::answering(false);
        assert!(!decide_offer(OfferConsent::Ask, &["a.txt"], 5, &mut asker));
        assert_eq!(asker.asked.len(), 1);
        assert!(decide_offer(
            OfferConsent::Always,
            &["a.txt"],
            5,
            &mut asker
        ));
        assert_eq!(asker.asked.len(), 1);
    }

    #[test]
    fn an_offered_name_cannot_drive_the_terminal() {
        let mut asker = Scripted::answering(false);
        decide_offer(
            OfferConsent::Ask,
            &["evil\u{1b}[2J\u{202e}txt.exe"],
            1,
            &mut asker,
        );
        let question = asker.asked.first().map_or("", String::as_str);
        assert!(!question.contains('\u{1b}'));
        assert!(!question.contains('\u{202e}'));
    }

    #[test]
    fn a_long_list_of_names_is_cut_short() {
        assert_eq!(describe_names(&["a", "b"]), "\"a\", \"b\"");
        assert_eq!(
            describe_names(&["a", "b", "c", "d", "e"]),
            "\"a\", \"b\", \"c\" and 2 more"
        );
    }

    #[test]
    fn only_a_clear_yes_counts() {
        assert!(is_yes("y\n"));
        assert!(is_yes(" YES "));
        assert!(!is_yes("\n"));
        assert!(!is_yes("yep"));
        assert!(!is_yes("n"));
    }
}
