//! Public hosted-search payloads shared by Responses input replay and output tracking.
use serde_json::Value;

pub(super) fn valid_search_string(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|text| text.len() <= 4096 && !text.trim().is_empty())
}

fn valid_url(value: &Value) -> bool {
    value.as_str().is_some_and(|raw| {
        raw.len() <= 4096
            && (raw.starts_with("https://") || raw.starts_with("http://"))
            && !raw.chars().any(|c| c.is_whitespace() || c.is_control())
            && url::Url::parse(raw).is_ok_and(|url| {
                url.host().is_some() && url.username().is_empty() && url.password().is_none()
            })
    })
}

pub(crate) fn valid_action(value: &Value) -> bool {
    let Some(action) = value.as_object() else {
        return false;
    };
    let Some(kind @ ("search" | "open_page" | "find_in_page")) =
        action.get("type").and_then(Value::as_str)
    else {
        return false;
    };
    action.iter().all(|(key, value)| {
        let optional = |valid: fn(&Value) -> bool| value.is_null() || valid(value);
        match (kind, key.as_str()) {
            (_, "type") => true,
            ("search", "query") | ("find_in_page", "pattern") => optional(valid_search_string),
            ("search", "queries") => optional(|value| {
                value.as_array().is_some_and(|queries| {
                    queries.len() <= 32 && queries.iter().all(valid_search_string)
                })
            }),
            ("open_page" | "find_in_page", "url") => optional(valid_url),
            _ => false,
        }
    })
}

pub(crate) fn valid_citation(value: &Value) -> bool {
    let Some(citation) = value.as_object() else {
        return false;
    };
    citation.len() == 5
        && citation.get("type").and_then(Value::as_str) == Some("url_citation")
        && citation.get("url").is_some_and(valid_url)
        && citation
            .get("title")
            .and_then(Value::as_str)
            .is_some_and(|title| title.len() <= 4096)
        && citation
            .get("start_index")
            .and_then(Value::as_u64)
            .zip(citation.get("end_index").and_then(Value::as_u64))
            .is_some_and(|(start, end)| start <= end && end <= u64::from(u32::MAX))
}
