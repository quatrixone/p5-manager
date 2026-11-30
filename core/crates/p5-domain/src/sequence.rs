//! Autoload sequences: what a sequence may contain, and the rules of the
//! watcher that starts one by itself. No I/O, so every rule here is tested
//! without a console. The twin of `backend/src/lib/sequenceChecks.js`.

use serde_json::Value;

/// The steps a sequence may be built from. Two of them need Remote Play,
/// which is a separate process, so the runner says so rather than the
/// builder refusing to save a sequence this core cannot finish.
pub const STEPS: &[&str] = &[
    "wait",
    "wol",
    "check_port",
    "payload",
    "download",
    "extract",
    "ftp_upload",
    "convert",
    "input_script",
    "rp_session",
    "klog_read",
    "lua_log_read",
];

/// How many steps one sequence may hold.
pub const MAX_STEPS: usize = 100;

/// What a `check_port` step should do when the port never opens: run a range
/// of earlier steps again, at most so many times.
#[derive(Debug, PartialEq, Eq)]
pub struct Retry {
    /// Both ends are indexes into the step list, inclusive.
    pub from: usize,
    pub to: usize,
    pub max_retries: u8,
}

/// The retry a `check_port` step asks for, or nothing when it asks for none.
/// `index` is where the step itself is, because a retry may only reach back
/// to earlier steps or to the check itself.
pub fn port_retry(step: &Value, index: usize) -> Result<Option<Retry>, String> {
    let number = |key: &str| {
        step.get(key).and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        })
    };
    let (from, to) = (number("retryFromStep"), number("retryToStep"));
    if from.is_none() && to.is_none() {
        return Ok(None);
    }
    let step_number = index + 1;
    let bad = || {
        Err(format!(
            "Step {step_number}: retry range must reference earlier steps or this check"
        ))
    };
    let Some(from) = from else { return bad() };
    let to = to.unwrap_or(from);
    if from < 1 || to < from || to > step_number as i64 {
        return bad();
    }
    let max_retries = number("maxRetries").unwrap_or(3);
    if !(0..=5).contains(&max_retries) {
        return Err("maxRetries must be 0 to 5".into());
    }
    Ok(Some(Retry {
        from: (from - 1) as usize,
        to: (to - 1) as usize,
        max_retries: max_retries as u8,
    }))
}

/// Whether a list of steps is one this app will save and run.
pub fn validate(steps: &Value) -> Result<&Vec<Value>, String> {
    let steps = steps
        .as_array()
        .filter(|steps| !steps.is_empty() && steps.len() <= MAX_STEPS)
        .ok_or_else(|| format!("steps must contain 1 to {MAX_STEPS} steps"))?;
    for (index, step) in steps.iter().enumerate() {
        let number = index + 1;
        let kind = step
            .get("type")
            .and_then(Value::as_str)
            .filter(|kind| STEPS.contains(kind))
            .ok_or_else(|| format!("Step {number}: unknown step type"))?;
        let whole = |key: &str, fallback: i64| -> Option<i64> {
            match step.get(key) {
                None | Some(Value::Null) => Some(fallback),
                Some(value) => value
                    .as_i64()
                    .or_else(|| value.as_str().and_then(|text| text.parse().ok())),
            }
        };
        if kind == "check_port" {
            match whole("port", 9021) {
                Some(port) if (1..=65535).contains(&port) => {}
                _ => return Err(format!("Step {number}: invalid port")),
            }
            match whole("waitSeconds", 0) {
                Some(seconds) if (0..=3600).contains(&seconds) => {}
                _ => return Err(format!("Step {number}: waitSeconds must be 0 to 3600")),
            }
            port_retry(step, index)?;
        }
        if kind == "wait" {
            match whole("duration", 0) {
                Some(ms) if (0..=3_600_000).contains(&ms) => {}
                _ => return Err(format!("Step {number}: invalid wait duration")),
            }
        }
    }
    Ok(steps)
}

/// How many retries each `check_port` step has left. A check's own budget is
/// never reset by its own retry - otherwise a check that sends the run back
/// past itself would re-arm itself and retry for ever. Another check inside
/// the range does start fresh, because for it this is a new attempt.
#[derive(Debug, Default)]
pub struct Budget {
    left: Vec<Option<u8>>,
}

impl Budget {
    pub fn new(steps: usize) -> Self {
        Self {
            left: vec![None; steps],
        }
    }

    /// Takes one retry for the check at `index`, which asked to run steps
    /// `from..=to` again. Answers how many are left after this one, or
    /// nothing when there are none and the run should fail.
    pub fn take(&mut self, index: usize, retry: &Retry) -> Option<u8> {
        let slot = self.left.get_mut(index)?;
        let left = slot.unwrap_or(retry.max_retries);
        if left == 0 {
            return None;
        }
        *slot = Some(left - 1);
        // Every other step in the range starts over on the next attempt.
        for (at, other) in self.left.iter_mut().enumerate() {
            if at != index && at >= retry.from && at <= retry.to {
                *other = None;
            }
        }
        Some(left - 1)
    }
}

// ── The watcher ────────────────────────────────────────────────────────────

/// The only trigger that starts a sequence by itself: a console that is on
/// while the payload loader's port stays closed - which is what a console
/// looks like after it has been restarted.
pub const LOADER_DOWN: &str = "loader_down";

pub fn normalize_trigger(trigger: Option<&str>) -> Option<&'static str> {
    match trigger {
        Some(LOADER_DOWN) => Some(LOADER_DOWN),
        _ => None,
    }
}

/// How often the console is looked at, which port, how long it has to stay
/// closed, and how long after a run the watcher stays out of the way.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct TriggerConfig {
    pub interval_s: u64,
    /// The port to watch, or nothing to use the console's own payload port.
    pub port: Option<u16>,
    pub closed_for_s: u64,
    pub cooldown_min: u64,
}

impl Default for TriggerConfig {
    fn default() -> Self {
        Self {
            interval_s: 30,
            port: None,
            closed_for_s: 30,
            cooldown_min: 10,
        }
    }
}

impl TriggerConfig {
    /// The saved settings, with every value held inside the range the UI
    /// offers and anything missing left at its default.
    pub fn parse(raw: Option<&str>) -> Self {
        let parsed: Value = raw
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or(Value::Null);
        let default = Self::default();
        let number = |key: &str, low: i64, high: i64, fallback: i64| -> i64 {
            parsed
                .get(key)
                .and_then(|value| {
                    value
                        .as_i64()
                        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
                })
                .map(|value| value.clamp(low, high))
                .unwrap_or(fallback)
        };
        Self {
            interval_s: number("intervalS", 10, 3600, default.interval_s as i64) as u64,
            port: u16::try_from(number("port", 1, 65535, 0)).ok().filter(|p| *p > 0),
            closed_for_s: number("closedForS", 0, 3600, default.closed_for_s as i64) as u64,
            cooldown_min: number("cooldownMin", 0, 1440, default.cooldown_min as i64) as u64,
        }
    }

    pub fn to_json(self) -> Value {
        serde_json::json!({
            "intervalS": self.interval_s,
            "port": self.port,
            "closedForS": self.closed_for_s,
            "cooldownMin": self.cooldown_min,
        })
    }
}

/// What the watcher knows about one console on this tick. Every one of these
/// is a reason not to take it over.
#[derive(Debug, Default, Clone, Copy)]
pub struct Facts {
    /// A sequence is already running, anywhere.
    pub busy: bool,
    /// When a run on this console last ended, in milliseconds.
    pub last_run_ended_at: u64,
    pub console_on: bool,
    /// The watched port answers, so whatever the sequence would start is up.
    pub port_open: bool,
    /// Someone is using Remote Play on this console.
    pub remote_play_busy: bool,
}

/// What the watcher decided, and the state it keeps: `down_since` is when the
/// port was first seen closed, and a holding reason resets it - so the port
/// has to stay closed for the whole time again once the reason is gone.
#[derive(Debug, PartialEq, Eq)]
pub struct Decision {
    pub run: bool,
    pub down_since: u64,
    pub reason: &'static str,
}

/// Whether a watcher may take over its console now. It steers a real
/// controller through Remote Play, so this errs towards leaving it alone.
pub fn should_trigger(
    last_run_at: u64,
    down_since: u64,
    config: TriggerConfig,
    now: u64,
    facts: Facts,
) -> Decision {
    let hold = |reason| Decision {
        run: false,
        down_since: 0,
        reason,
    };
    if facts.busy {
        return hold("a sequence is already running");
    }
    // The cooldown counts any run on this console, not only the watcher's
    // own: a manual run that just failed leaves exactly the state that would
    // trigger this watcher, and it must not pick up where a person left off.
    let quiet = last_run_at.max(facts.last_run_ended_at);
    if quiet > 0 && now.saturating_sub(quiet) < config.cooldown_min * 60_000 {
        return hold("a run on this console finished less than the cooldown ago");
    }
    if !facts.console_on {
        return hold("the console is not on");
    }
    if facts.port_open {
        return hold("the watched port answers");
    }
    if facts.remote_play_busy {
        return hold("Remote Play is in use on this console");
    }
    let down_since = if down_since == 0 { now } else { down_since };
    if now.saturating_sub(down_since) < config.closed_for_s * 1000 {
        return Decision {
            run: false,
            down_since,
            reason: "the port has not been closed for long enough",
        };
    }
    Decision {
        run: true,
        down_since: 0,
        reason: "the console is on and the watched port is closed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_sequence_has_between_one_and_a_hundred_known_steps() {
        assert!(validate(&json!([{ "type": "wol" }])).is_ok());
        assert_eq!(
            validate(&json!([])).unwrap_err(),
            "steps must contain 1 to 100 steps"
        );
        assert!(validate(&json!("not a list")).is_err());
        let too_many: Vec<Value> = (0..101).map(|_| json!({ "type": "wol" })).collect();
        assert!(validate(&Value::Array(too_many)).is_err());
        assert_eq!(
            validate(&json!([{ "type": "launch_rocket" }])).unwrap_err(),
            "Step 1: unknown step type"
        );
    }

    #[test]
    fn a_wait_and_a_port_check_are_held_to_their_ranges() {
        assert!(validate(&json!([{ "type": "wait", "duration": 5000 }])).is_ok());
        // A step that leaves a value out takes its default.
        assert!(validate(&json!([{ "type": "wait" }, { "type": "check_port" }])).is_ok());
        assert_eq!(
            validate(&json!([{ "type": "wait", "duration": 3_600_001 }])).unwrap_err(),
            "Step 1: invalid wait duration"
        );
        assert_eq!(
            validate(&json!([{ "type": "check_port", "port": 70000 }])).unwrap_err(),
            "Step 1: invalid port"
        );
        assert_eq!(
            validate(&json!([{ "type": "check_port", "waitSeconds": 99999 }])).unwrap_err(),
            "Step 1: waitSeconds must be 0 to 3600"
        );
        // The UI sends numbers as text from an input box.
        assert!(validate(&json!([{ "type": "check_port", "port": "2120" }])).is_ok());
    }

    #[test]
    fn a_retry_may_only_reach_back_to_steps_that_already_ran() {
        let step = json!({ "retryFromStep": 1, "retryToStep": 2, "maxRetries": 2 });
        assert_eq!(
            port_retry(&step, 2).unwrap(),
            Some(Retry {
                from: 0,
                to: 1,
                max_retries: 2
            })
        );
        // Only a start: the range is that one step.
        assert_eq!(
            port_retry(&json!({ "retryFromStep": 2 }), 2).unwrap(),
            Some(Retry {
                from: 1,
                to: 1,
                max_retries: 3
            })
        );
        // Nothing asked for.
        assert_eq!(port_retry(&json!({}), 0).unwrap(), None);
        // A range that reaches past this check, backwards, or out of bounds.
        assert!(port_retry(&json!({ "retryFromStep": 1, "retryToStep": 9 }), 2).is_err());
        assert!(port_retry(&json!({ "retryFromStep": 3, "retryToStep": 1 }), 3).is_err());
        assert!(port_retry(&json!({ "retryFromStep": 0 }), 2).is_err());
        assert!(port_retry(&json!({ "retryFromStep": 1, "maxRetries": 9 }), 2).is_err());
    }

    #[test]
    fn a_check_never_resets_its_own_retries_however_far_back_it_reaches() {
        // The check is step 2 and sends the run back through itself, which is
        // what the builder writes when a payload has to be sent again.
        let retry = Retry {
            from: 0,
            to: 1,
            max_retries: 2,
        };
        let mut budget = Budget::new(2);
        assert_eq!(budget.take(1, &retry), Some(1));
        assert_eq!(budget.take(1, &retry), Some(0));
        // Out of retries: the run fails rather than going round again.
        assert_eq!(budget.take(1, &retry), None);
    }

    #[test]
    fn another_check_inside_the_range_starts_over_on_each_attempt() {
        // Step 4 sends the run back to step 1; step 2 is a check of its own.
        let outer = Retry {
            from: 0,
            to: 3,
            max_retries: 2,
        };
        let inner = Retry {
            from: 0,
            to: 1,
            max_retries: 1,
        };
        let mut budget = Budget::new(4);
        assert_eq!(budget.take(1, &inner), Some(0));
        assert_eq!(budget.take(1, &inner), None);
        // The outer one going round is a new attempt for the inner one.
        assert_eq!(budget.take(3, &outer), Some(1));
        assert_eq!(budget.take(1, &inner), Some(0));
        // And the outer one still only has what it had.
        assert_eq!(budget.take(3, &outer), Some(0));
        assert_eq!(budget.take(3, &outer), None);
    }

    #[test]
    fn the_triggers_settings_are_held_inside_what_the_ui_offers() {
        let default = TriggerConfig::parse(None);
        assert_eq!(default, TriggerConfig::default());
        assert_eq!(TriggerConfig::parse(Some("not json")), TriggerConfig::default());
        let saved = TriggerConfig::parse(Some(
            r#"{ "intervalS": 5, "port": 70000, "closedForS": 120, "cooldownMin": 9999 }"#,
        ));
        // Each one is clamped rather than refused, as the Node backend does.
        assert_eq!(saved.interval_s, 10);
        assert_eq!(saved.port, Some(65535));
        assert_eq!(saved.closed_for_s, 120);
        assert_eq!(saved.cooldown_min, 1440);
        assert_eq!(normalize_trigger(Some("loader_down")), Some("loader_down"));
        assert_eq!(normalize_trigger(Some("whenever")), None);
        assert_eq!(normalize_trigger(None), None);
    }

    #[test]
    fn the_watcher_leaves_the_console_alone_for_every_reason_there_is() {
        let config = TriggerConfig::default();
        let on = Facts {
            console_on: true,
            ..Facts::default()
        };
        let now = 10_000_000;

        // Everything that holds it off, in the order it is asked.
        assert!(!should_trigger(0, 0, config, now, Facts { busy: true, ..on }).run);
        assert_eq!(
            should_trigger(now - 60_000, 0, config, now, on).reason,
            "a run on this console finished less than the cooldown ago"
        );
        assert_eq!(
            should_trigger(0, 0, config, now, Facts::default()).reason,
            "the console is not on"
        );
        assert_eq!(
            should_trigger(
                0,
                0,
                config,
                now,
                Facts {
                    port_open: true,
                    ..on
                }
            )
            .reason,
            "the watched port answers"
        );
        assert_eq!(
            should_trigger(
                0,
                0,
                config,
                now,
                Facts {
                    remote_play_busy: true,
                    ..on
                }
            )
            .reason,
            "Remote Play is in use on this console"
        );
        // A run somewhere else on this console counts for the cooldown too.
        assert!(
            !should_trigger(
                0,
                0,
                config,
                now,
                Facts {
                    last_run_ended_at: now - 1000,
                    ..on
                }
            )
            .run
        );
    }

    #[test]
    fn the_port_has_to_stay_closed_for_the_whole_time() {
        let config = TriggerConfig::default();
        let on = Facts {
            console_on: true,
            ..Facts::default()
        };
        let now = 10_000_000;

        // First seen closed now: it waits, and remembers when that was.
        let first = should_trigger(0, 0, config, now, on);
        assert!(!first.run);
        assert_eq!(first.down_since, now);

        // Closed for less than the configured time: still waiting.
        assert!(!should_trigger(0, now - 10_000, config, now, on).run);
        // Long enough, and nothing else in the way.
        let go = should_trigger(0, now - 31_000, config, now, on);
        assert!(go.run);
        assert_eq!(go.down_since, 0);

        // A holding reason forgets how long it had been closed, so the wait
        // starts again once the reason is gone.
        let held = should_trigger(
            0,
            now - 31_000,
            config,
            now,
            Facts {
                port_open: true,
                ..on
            },
        );
        assert_eq!(held.down_since, 0);
    }
}
