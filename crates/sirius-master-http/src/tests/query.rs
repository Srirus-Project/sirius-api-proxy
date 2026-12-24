//! The query of the history routes.

use crate::query::HistoryQuery;
use axum::{extract::Query, http::Uri};
use serde::de::DeserializeOwned;
use sirius_core::error::AppError;

fn parse<C: DeserializeOwned>(query: &str) -> Option<HistoryQuery<C>> {
    let uri: Uri = format!("/history{query}").parse().unwrap();
    Query::try_from_uri(&uri).ok().map(|Query(query)| query)
}

#[test]
fn a_history_query_has_a_default_page_and_the_cursor_of_its_store() {
    let query = parse::<String>("").unwrap();
    assert_eq!(query.before, None);
    assert_eq!(query.limit(100).unwrap(), 20);
    let query = parse::<String>("?before=master-1&limit=3").unwrap();
    assert_eq!(query.before.as_deref(), Some("master-1"));
    assert_eq!(query.limit(100).unwrap(), 3);
    let query = parse::<i64>("?before=-7").unwrap();
    assert_eq!(query.before, Some(-7));
    for refused in [
        "?after=1",
        "?limit=",
        "?limit=-1",
        "?limit=ten",
        "?limit=1&limit=2",
    ] {
        assert!(parse::<String>(refused).is_none(), "{refused}");
    }
    assert!(parse::<i64>("?before=master-1").is_none());
}

#[test]
fn the_longest_history_page_belongs_to_the_route() {
    let limit = |asked: &str, longest| {
        let query = parse::<i64>(&format!("?limit={asked}")).unwrap();
        query.limit(longest)
    };
    assert_eq!(limit("1", 100).unwrap(), 1);
    assert_eq!(limit("100", 100).unwrap(), 100);
    assert_eq!(limit("200", 200).unwrap(), 200);
    for (asked, longest) in [("0", 100), ("101", 100), ("201", 200)] {
        assert!(
            matches!(limit(asked, longest), Err(AppError::InvalidRequest)),
            "{asked} of {longest}"
        );
    }
}
