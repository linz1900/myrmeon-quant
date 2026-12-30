//! Read-only annotations for rows left after every local native identity
//! and original inventory entry has matched. No additional network read.
use super::*;

const LIMIT: usize = 32;

impl History {
    pub(super) fn unmatched_candidates(
        &self,
        core: &EconomicCore,
        opening: &Opening,
    ) -> Option<(Digest, Json)> {
        let d = &core.config().descriptor;
        if core.client_range_head().is_none() {
            return None;
        }
        let parent = if d.product == Product::Spot {
            "orderListId"
        } else {
            "algoId"
        };
        let rows = self
            .orders
            .iter()
            .map(|(k, v)| ("orderId", k, v))
            .chain(self.parents.iter().map(|(k, v)| (parent, k, v)));
        let mut details = Vec::new();
        for (kind, (symbol, id), row) in rows.take(LIMIT) {
            if kind == "orderId"
                && core
                    .order_by_venue_id(&InstrumentId::new(symbol.as_str()).ok()?, &id.to_string())
                    .is_some()
            {
                continue;
            }
            if let Some(detail) = describe(row, kind, symbol, *id, |client| {
                core.client_tag_hint(&d.account, &d.venue, d.product, client)
            }) {
                details.push(detail);
            }
        }
        if details.is_empty() {
            return None;
        }
        // Include even the unmatched trades and the pages that carried no
        // displayable ID. A changed page suppresses the entire annotation.
        let digest = Digest::of_json(
            &Json::object()
                .set("origin", Json::str(opening.origin.pin.hex()))
                .set("pages", Json::array(self.boundaries.clone())),
        );
        Some((
            digest,
            Json::object()
                .set(
                    "details_truncated",
                    Json::Bool(self.orders.len() + self.parents.len() > LIMIT),
                )
                .set("orders", Json::array(details)),
        ))
    }
}

fn describe(
    row: &Json,
    kind: &str,
    symbol: &str,
    id: i64,
    lookup: impl Fn(&str) -> Json,
) -> Option<Json> {
    if row.str_field("symbol").ok()? != symbol || row.int_field(kind).ok()? != id {
        return None;
    }
    let names: &[&str] = match kind {
        "orderId" => &["origClientOrderId", "clientOrderId"],
        "algoId" => &["clientAlgoId"],
        "orderListId" => &["listClientOrderId"],
        _ => return None,
    };
    let mut aliases = Vec::new();
    for field in names {
        let Ok(client) = row.str_field(field) else {
            continue;
        };
        let hint = lookup(client);
        if hint.bool_field("candidate_only") == Ok(true) {
            aliases.push(
                Json::object()
                    .set("source", Json::str(*field))
                    .set("client_order_id", Json::str(client))
                    .set("candidate", hint),
            );
        }
    }
    if aliases.is_empty() {
        return None;
    }
    Some(
        Json::object()
            .set("attribution", Json::str("EXTERNAL"))
            .set("instrument", Json::str(symbol))
            .set("native_id_type", Json::str(kind))
            .set("native_id", Json::str(id.to_string()))
            .set("aliases", Json::array(aliases)),
    )
}

#[test]
fn rv2_external_client_native_rows_require_native_key_and_matching_alias() {
    let row = Json::parse(
        r#"{"symbol":"BTCUSDT","orderId":17,"clientOrderId":"unknown",
        "origClientOrderId":"known","algoId":85,"clientAlgoId":"known",
        "orderListId":7,"listClientOrderId":"unknown"}"#,
    )
    .unwrap();
    let hint = |s: &str| {
        if s == "known" {
            Json::object().set("candidate_only", Json::Bool(true))
        } else {
            Json::Null
        }
    };
    let order = describe(&row, "orderId", "BTCUSDT", 17, hint).unwrap();
    assert_eq!(order.str_field("attribution"), Ok("EXTERNAL"));
    let rows = order.get("aliases").unwrap().as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].str_field("source"), Ok("origClientOrderId"));
    assert!(describe(&row, "orderId", "BTCUSDT", 18, hint).is_none());
    assert!(describe(&row, "orderId", "ETHUSDT", 17, hint).is_none());
    assert!(describe(&row, "orderListId", "BTCUSDT", 7, hint).is_none());
    assert!(describe(&row, "algoId", "BTCUSDT", 85, hint).is_some());
    assert!(describe(&row, "algoId", "BTCUSDT", 85, |_| Json::object()).is_none());
}
