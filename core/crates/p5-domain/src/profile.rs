//! A console row, as the web UI and the settings bundle see it.

/// Every column a console carries. The order is the order a bundle shows them
/// in, and `id` is the only one a user never sets.
pub const PROFILE_COLUMNS: &[&str] = &[
    "name",
    "ip_address",
    "mac_address",
    "is_default",
    "port",
    "ftp_port",
    "console_type",
    "credential",
    "psn_account_id",
    "psn_online_id",
    "sony_account_id",
    "sony_online_id",
    "console_user",
    "rp_user_profile",
];

/// Whether a JSON value means yes, across the three ways the old rows spell it.
pub fn truthy(value: &serde_json::Value) -> Option<bool> {
    match value {
        serde_json::Value::Bool(b) => Some(*b),
        serde_json::Value::Number(n) => Some(n.as_i64().unwrap_or(0) != 0),
        serde_json::Value::String(s) => Some(s == "1" || s == "true"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_old_spellings_of_yes_all_count() {
        assert_eq!(truthy(&json!(1)), Some(true));
        assert_eq!(truthy(&json!(0)), Some(false));
        assert_eq!(truthy(&json!("1")), Some(true));
        assert_eq!(truthy(&json!(true)), Some(true));
        assert_eq!(truthy(&json!(null)), None);
    }
}
