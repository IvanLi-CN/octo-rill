//! Stage-A retirement switch for the translation capability.
//!
//! Translation is retired in favour of polished reading. Stage A keeps the
//! historical rows and wire shapes readable but stops new translation work and
//! refuses translation-only requests with `410 Gone`. Stage B removes the
//! remaining fields, endpoints and rows.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

/// Request kinds owned by the retired translation pipeline. The `_smart`
/// kinds belong to polished reading and must keep working.
const RETIRED_TRANSLATION_KINDS: &[&str] = &[
    "release_summary",
    "release_detail",
    "announcement_summary",
    "announcement_detail",
    "notification",
];

pub(crate) fn is_retired_kind(kind: &str) -> bool {
    RETIRED_TRANSLATION_KINDS.contains(&kind.trim())
}

/// Stage-A endpoint gate. Kept as a function rather than a `const` so the
/// retired handler bodies remain compiled until stage B removes them.
pub(crate) fn endpoint_retired() -> bool {
    true
}

/// Stage-A generation gate for sync preheat and background workers.
pub(crate) fn generation_retired() -> bool {
    true
}

pub(crate) fn retired_response() -> Response {
    (
        StatusCode::GONE,
        Json(json!({
            "code": "translation_retired",
            "message": "translation capability is retired; use polished reading"
        })),
    )
        .into_response()
}

pub(crate) fn retired_json() -> (StatusCode, Json<Value>) {
    (
        StatusCode::GONE,
        Json(json!({
            "code": "translation_retired",
            "message": "translation capability is retired; use polished reading"
        })),
    )
}

/// Stage-A wire compatibility: keep the member but never expose translation.
pub(crate) fn hide_translated(_value: Option<Value>) -> Value {
    Value::Null
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translation_kinds_are_retired_but_polish_is_not() {
        for kind in RETIRED_TRANSLATION_KINDS {
            assert!(is_retired_kind(kind));
        }
        assert!(!is_retired_kind("release_smart"));
        assert!(!is_retired_kind("announcement_smart"));
        assert!(!is_retired_kind("notification_smart"));
        assert!(!is_retired_kind("unknown"));
    }

    #[test]
    fn stage_a_hides_translated_payload() {
        assert_eq!(
            hide_translated(Some(json!({"status": "ready"}))),
            Value::Null
        );
        assert_eq!(hide_translated(None), Value::Null);
    }

    #[test]
    fn retired_responses_are_gone() {
        assert_eq!(retired_response().status(), StatusCode::GONE);
        let (status, Json(body)) = retired_json();
        assert_eq!(status, StatusCode::GONE);
        assert_eq!(body["code"], "translation_retired");
    }
}
