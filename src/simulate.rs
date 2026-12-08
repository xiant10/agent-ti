//! Simulated sessions (the workspace's openspec change improve-agent-setup): a session on a
//! draft runs on a simulated grant, so `ai-gateway-tools` withholds every effect, and a teammate's
//! test session may name the admin whose draft it runs and who may watch it.
use serde_json::{Value, json};

/// Metadata a session keeps from its creation: `session.update` can't change them.
pub const FIXED: [&str; 5] = [
    "simulate",
    "configDraft",
    "skillDraft",
    "draftAuthor",
    "observer",
];

/// Whether the metadata asks for a draft: of the tenant's configuration or of a skill.
pub fn is_draft(metadata: &Value) -> bool {
    metadata.get("configDraft").and_then(Value::as_bool) == Some(true)
        || metadata
            .get("skillDraft")
            .and_then(Value::as_str)
            .is_some_and(|n| !n.is_empty())
}

/// Whether the session runs simulated.
pub fn is_simulated(metadata: &Value) -> bool {
    metadata.get("simulate").and_then(Value::as_bool) == Some(true)
}

/// Agent accounts never sign in, so only a service (`t10-automations`) can create their sessions.
pub fn is_agent_account(user_id: &str) -> bool {
    user_id.starts_with("acc_")
}

/// The metadata a new session is stored with. A draft, a token from a simulated grant, or a
/// caller asking for it makes the session simulated, and that can't be undone. `draftAuthor` and
/// `observer` stay only on a simulated session owned by an agent account; anywhere else they'd
/// let a caller borrow someone's draft or hand someone a reader's seat, so they're dropped.
pub fn new_session_metadata(asked: Option<&Value>, owner: &str, token_simulated: bool) -> Value {
    let mut metadata = match asked {
        Some(Value::Object(m)) => Value::Object(m.clone()),
        _ => json!({}),
    };
    let simulated = is_draft(&metadata) || is_simulated(&metadata) || token_simulated;
    let map = metadata.as_object_mut().expect("an object");
    map.remove("simulate");
    if simulated {
        map.insert("simulate".into(), json!(true));
    }
    let keep_people = simulated && is_agent_account(owner);
    for key in ["draftAuthor", "observer"] {
        let valid = map
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|v| !v.is_empty() && v.len() <= 256);
        if !(keep_people && valid) {
            map.remove(key);
        }
    }
    metadata
}

/// Whose draft a session's turns read: the admin who started a teammate's test session, or else
/// the session's owner.
pub fn draft_author<'a>(metadata: &'a Value, owner: &'a str) -> &'a str {
    if is_simulated(metadata)
        && is_agent_account(owner)
        && let Some(author) = metadata.get("draftAuthor").and_then(Value::as_str)
    {
        return author;
    }
    owner
}

/// The person who may read a teammate's simulated test session, if any.
pub fn observer<'a>(metadata: &'a Value, owner: &str) -> Option<&'a str> {
    if !(is_simulated(metadata) && is_agent_account(owner)) {
        return None;
    }
    metadata
        .get("observer")
        .and_then(Value::as_str)
        .filter(|o| !o.is_empty())
}

/// `session.update`'s new metadata, with the fixed keys kept as they were. A request that names
/// one with another value is refused; one that leaves it out keeps it.
pub fn keep_fixed(current: &Value, next: Value) -> Result<Value, &'static str> {
    let mut next = match next {
        Value::Object(m) => Value::Object(m),
        _ => json!({}),
    };
    let map = next.as_object_mut().expect("an object");
    for key in FIXED {
        let was = current.get(key);
        match (map.get(key), was) {
            (Some(now), Some(was)) if now == was => {}
            (Some(_), _) => {
                return Err(
                    "simulate, configDraft, skillDraft, draftAuthor and observer can't change after a session is created",
                );
            }
            (None, Some(was)) => {
                map.insert(key.to_string(), was.clone());
            }
            (None, None) => {}
        }
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drafts_and_simulated_tokens_make_a_simulated_session() {
        let m = new_session_metadata(Some(&json!({"configDraft": true})), "usr_ada", false);
        assert!(is_simulated(&m));
        let m = new_session_metadata(Some(&json!({"skillDraft": "weather"})), "usr_ada", false);
        assert!(is_simulated(&m));
        let m = new_session_metadata(Some(&json!({"skillDraft": ""})), "usr_ada", false);
        assert!(!is_simulated(&m));
        let m = new_session_metadata(None, "acc_lead", true);
        assert!(is_simulated(&m));
        // Asking for simulate: false doesn't undo a draft.
        let m = new_session_metadata(
            Some(&json!({"configDraft": true, "simulate": false})),
            "usr_ada",
            false,
        );
        assert!(is_simulated(&m));
        let m = new_session_metadata(Some(&json!({"title": "x"})), "usr_ada", false);
        assert_eq!(m, json!({"title": "x"}));
    }

    #[test]
    fn a_person_cant_borrow_a_draft_or_seat_an_observer() {
        let asked = json!({"configDraft": true, "draftAuthor": "usr_admin", "observer": "usr_eve"});
        let m = new_session_metadata(Some(&asked), "usr_ada", false);
        assert!(m.get("draftAuthor").is_none() && m.get("observer").is_none());
        assert_eq!(draft_author(&m, "usr_ada"), "usr_ada");
        assert_eq!(observer(&m, "usr_ada"), None);
        // A teammate's simulated test session keeps both.
        let m = new_session_metadata(Some(&asked), "acc_lead", true);
        assert_eq!(draft_author(&m, "acc_lead"), "usr_admin");
        assert_eq!(observer(&m, "acc_lead"), Some("usr_eve"));
        // A teammate's ordinary run keeps neither.
        let m = new_session_metadata(
            Some(&json!({"draftAuthor": "usr_admin", "observer": "usr_eve"})),
            "acc_lead",
            false,
        );
        assert_eq!(observer(&m, "acc_lead"), None);
        assert_eq!(draft_author(&m, "acc_lead"), "acc_lead");
    }

    #[test]
    fn fixed_keys_survive_updates() {
        let current = json!({"configDraft": true, "simulate": true, "title": "a"});
        let kept = keep_fixed(&current, json!({"title": "b"})).unwrap();
        assert_eq!(
            kept,
            json!({"configDraft": true, "simulate": true, "title": "b"})
        );
        assert!(keep_fixed(&current, json!({"simulate": false})).is_err());
        assert!(keep_fixed(&current, json!({"observer": "usr_eve"})).is_err());
        assert!(keep_fixed(&current, json!({"simulate": true, "title": "c"})).is_ok());
    }
}
