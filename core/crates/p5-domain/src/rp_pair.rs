//! Pairing a console for Remote Play, as far as it is rules rather than
//! sockets: which payload does what, where a PS4's answer is read from, and
//! what the payloads print.
//!
//! Three steps, and the web UI walks them in this order:
//!
//! 1. **activate-account** (`offact`) - only for a console with no PSN
//!    account signed in. The payload writes an account id into the console's
//!    own registry slot, so Remote Play has an account to pair to.
//! 2. **get-pin** - the payload asks the console for an eight digit code and
//!    prints it with the account it belongs to.
//! 3. **register** - chiaki's registration, with that account and that code;
//!    what comes back is the pairing a session is opened with.
//!
//! The twin of `backend/src/lib/ps4RemotePlay.js` and the parsing in
//! `backend/src/routes/remoteplay.js`.

use serde_json::{json, Value};

/// The payload that asks for a code, per console.
pub const PIN_PS5: &str = "rp-get-pin.elf";
pub const PIN_PS4: &str = "rp-get-pin-ps4.bin";
/// The payload that writes an account into the console's registry.
pub const OFFACT_PS5: &str = "offact.elf";
pub const OFFACT_PS4: &str = "offact-ps4.bin";
/// Where `offact` reads a host-supplied account id from.
pub const OFFACT_TRIGGER: &str = "/data/.p5manager-offact";

/// Which of the two things is being done. A PS4 writes its output to a log
/// file per operation, because GoldHEN's BinLoader closes the socket without
/// a word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Pin,
    Activate,
}

impl Operation {
    pub fn payload(&self, ps4: bool) -> &'static str {
        match (self, ps4) {
            (Operation::Pin, false) => PIN_PS5,
            (Operation::Pin, true) => PIN_PS4,
            (Operation::Activate, false) => OFFACT_PS5,
            (Operation::Activate, true) => OFFACT_PS4,
        }
    }

    /// The log a PS4's payload writes what it did into.
    pub fn ps4_log(&self) -> &'static str {
        match self {
            Operation::Pin => "/data/.p5manager-rp-get-pin-ps4.log",
            Operation::Activate => "/data/.p5manager-offact-ps4.log",
        }
    }
}

/// Everything either payload prints, as far as this app reads it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Said {
    /// Eight digits as the screen shows them: "1234 5678".
    pub pin: Option<String>,
    /// The PSN account id, as the payload printed it (base64).
    pub account_id: Option<String>,
    pub account_id_hex: Option<String>,
    /// The signed-in user's display name.
    pub online_id: Option<String>,
    /// "yes", "already" or "failed", for an activation.
    pub activated: Option<String>,
    pub slot: Option<i64>,
    pub error: Option<String>,
    /// The payload found an older copy of itself and stopped it; the code the
    /// console is showing belongs to that one.
    pub old_instance: bool,
    /// It could not get at the console's Remote Play service, which is what
    /// kstuff or ShadowMountPlus holding ptrace looks like.
    pub stuck: bool,
    /// The payload said it was finished, which a PS4's log ends with.
    pub done: bool,
    pub log: Vec<String>,
}

impl Said {
    /// Reads one more line. The payloads print the same labels on both
    /// consoles, so this is the one parser.
    pub fn read(&mut self, line: &str) {
        let line = line.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        self.log.push(trimmed.to_string());
        let after = |label: &str| -> Option<String> {
            trimmed
                .strip_prefix(label)
                .map(|rest| rest.trim().to_string())
                .filter(|rest| !rest.is_empty())
        };
        if let Some(code) = after("Pin code:") {
            // "1234 5678", and the digits may come with or without the space.
            let digits: String = code.chars().filter(char::is_ascii_digit).collect();
            if digits.len() == 8 {
                self.pin = Some(format!("{} {}", &digits[..4], &digits[4..]));
            }
        }
        if let Some(id) = after("Account ID:") {
            if id.len() >= 8
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=')
            {
                self.account_id = Some(id);
            }
        }
        if let Some(hex) = after("Account ID hex:").or_else(|| after("Account ID (hex):")) {
            self.account_id_hex = Some(hex.trim_start_matches("0x").to_string());
        }
        if let Some(user) = after("User:") {
            if user != "(unknown)" {
                self.online_id = Some(user);
            }
        }
        if let Some(state) = after("Activated:") {
            if ["yes", "already", "failed"].contains(&state.as_str()) {
                self.activated = Some(state);
            }
        }
        if let Some(slot) = after("Slot:") {
            self.slot = slot.parse().ok();
        }
        if let Some(why) = after("Error:") {
            self.error = Some(why);
        }
        if trimmed.eq_ignore_ascii_case("done") {
            self.done = true;
        }
        let lowered = trimmed.to_ascii_lowercase();
        if lowered.contains("send again to get a new pin code") {
            self.old_instance = true;
        }
        if lowered.contains("timed out")
            || lowered.contains("too many spurious")
            || lowered.contains("gave up waiting")
            || lowered.contains("failed to allocate pincode")
        {
            self.stuck = true;
        }
    }

    pub fn read_all(text: &str) -> Self {
        let mut said = Self::default();
        for line in text.lines() {
            said.read(line);
        }
        said
    }

    /// Whether a code was captured with the account it belongs to, which is
    /// everything the next step needs.
    pub fn has_pin(&self) -> bool {
        self.pin.is_some() && self.account_id.is_some()
    }

    /// Whether an account ended up in the console's registry.
    pub fn activated_ok(&self) -> bool {
        self.account_id.is_some() && matches!(self.activated.as_deref(), Some("yes") | Some("already"))
    }

    /// What to tell the user when no code came out of it.
    pub fn why_no_pin(&self) -> String {
        if self.stuck {
            "rp-get-pin could not get at the console's Remote Play service (kstuff or \
             ShadowMountPlus is probably holding ptrace). Restart the console and run this \
             before any other payload."
                .into()
        } else if self.old_instance {
            "An older copy of the payload was running and has just been stopped. Try again in a \
             couple of seconds."
                .into()
        } else if self.log.is_empty() {
            "The payload said nothing - it may not have started. Send it by hand from the \
             Payloads tab to see what happens."
                .into()
        } else {
            "The payload ran but no code came out of it. The console may be showing one as a \
             notification; the log below is what it said."
                .into()
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "pin": self.pin,
            "account_id": self.account_id,
            "account_id_hex": self.account_id_hex,
            "online_id": self.online_id,
            "user": self.online_id,
            "activated": self.activated,
            "slot": self.slot,
            "log": self.log,
        })
    }
}

/// What goes in the trigger file: the account the payload should write when
/// the console itself has none.
pub fn trigger_body(account_id: &str, online_id: Option<&str>) -> String {
    let mut body = format!(
        "# P5 Manager - host-supplied PSN account_id for offact\n{}\n",
        account_id.trim()
    );
    if let Some(online_id) = online_id.map(str::trim).filter(|id| !id.is_empty()) {
        body.push_str(online_id);
        body.push('\n');
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_and_its_account_are_read_out_of_what_the_payload_printed() {
        let said = Said::read_all(
            "rp-get-pin 1.2\nUser: SomeHandle\nPin code: 1234 5678\n\
             Account ID: AbCdEfGhIj0=\nTimeout: 120 seconds\n",
        );
        assert_eq!(said.pin.as_deref(), Some("1234 5678"));
        assert_eq!(said.account_id.as_deref(), Some("AbCdEfGhIj0="));
        assert_eq!(said.online_id.as_deref(), Some("SomeHandle"));
        assert!(said.has_pin());
        assert!(!said.stuck && !said.old_instance);

        // The PS4's payload prints the same labels, and ends with "Done".
        let ps4 = Said::read_all("Pin code: 87654321\nAccount ID: AbCdEfGhIj0=\nDone\n");
        assert_eq!(ps4.pin.as_deref(), Some("8765 4321"));
        assert!(ps4.done && ps4.has_pin());
    }

    #[test]
    fn an_activation_says_whether_it_took() {
        let said = Said::read_all(
            "User: SomeHandle\nAccount ID: AbCdEfGhIj0=\nAccount ID hex: 0011223344556677\n\
             Slot: 3\nActivated: yes\nDone\n",
        );
        assert!(said.activated_ok());
        assert_eq!(said.slot, Some(3));
        assert_eq!(said.account_id_hex.as_deref(), Some("0011223344556677"));

        // It ran, and said it could not.
        let failed = Said::read_all("Activated: failed\nError: no user signed in\n");
        assert!(!failed.activated_ok());
        assert_eq!(failed.error.as_deref(), Some("no user signed in"));
    }

    #[test]
    fn what_went_wrong_is_said_in_words_a_user_can_act_on() {
        let stuck = Said::read_all("sceRemoteplayGeneratePinCode: gave up waiting\n");
        assert!(stuck.stuck);
        assert!(stuck.why_no_pin().contains("ptrace"));

        let old = Said::read_all("An instance is already running. Send again to get a new pin code\n");
        assert!(old.old_instance);
        assert!(old.why_no_pin().contains("older copy"));

        assert!(Said::default().why_no_pin().contains("said nothing"));
        // Output with nothing in it that matters.
        let ran = Said::read_all("rp-get-pin 1.2\nhello\n");
        assert!(!ran.has_pin());
        assert!(ran.why_no_pin().contains("no code came out"));
        assert_eq!(ran.log.len(), 2);
    }

    #[test]
    fn each_payload_and_each_log_belongs_to_one_step() {
        assert_eq!(Operation::Pin.payload(false), PIN_PS5);
        assert_eq!(Operation::Pin.payload(true), PIN_PS4);
        assert_eq!(Operation::Activate.payload(false), OFFACT_PS5);
        assert_eq!(Operation::Activate.payload(true), OFFACT_PS4);
        assert!(Operation::Pin.ps4_log().ends_with("rp-get-pin-ps4.log"));
        assert!(Operation::Activate.ps4_log().ends_with("offact-ps4.log"));
    }

    #[test]
    fn the_trigger_file_carries_the_account_and_nothing_else() {
        let body = trigger_body("AbCdEfGhIj0=", Some("SomeHandle"));
        let lines: Vec<&str> = body.lines().collect();
        assert!(lines[0].starts_with('#'));
        assert_eq!(lines[1], "AbCdEfGhIj0=");
        assert_eq!(lines[2], "SomeHandle");
        // Without a name it is one line of data.
        assert_eq!(trigger_body("AbCdEfGhIj0=", None).lines().count(), 2);
        assert_eq!(trigger_body("AbCdEfGhIj0=", Some("  ")).lines().count(), 2);
    }
}
