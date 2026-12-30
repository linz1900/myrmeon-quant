//! Diagnostics only. The original external obligation, settlement, recovery
//! eligibility and action permissions are independent of all matches here.
use super::{EconomicCore, Json};
use myrmeon_core::ids::{AccountId, InstrumentId, Product, VenueId};

const MAX_DETAILS: usize = 32;

pub(super) fn append(core: &EconomicCore, diagnostics: Json) -> Json {
    let d = &core.config().descriptor;
    let rows = core.external_order_obligations();
    if rows.len() == 0 || core.client_range_head().is_none() {
        return diagnostics;
    }
    let truncated = rows.len() > MAX_DETAILS;
    let hints = rows
        .take(MAX_DETAILS)
        .filter_map(|row| {
            describe(
                row,
                &d.account,
                &d.venue,
                d.product,
                |symbol, native| core.order_by_venue_id(symbol, native).is_some(),
                |client| core.client_tag_hint(&d.account, &d.venue, d.product, client),
            )
        })
        .collect::<Vec<_>>();
    if hints.is_empty() && !truncated {
        return diagnostics;
    }
    diagnostics.set(
        "external_client_candidates",
        Json::object()
            .set("details_truncated", Json::Bool(truncated))
            .set("orders", Json::array(hints)),
    )
}

fn describe(
    row: &Json,
    account: &AccountId,
    venue: &VenueId,
    product: Product,
    locally_bound: impl FnOnce(&InstrumentId, &str) -> bool,
    lookup: impl Fn(&str) -> Json,
) -> Option<Json> {
    let key = row.get("native_key")?;
    let symbol = InstrumentId::new(key.str_field("instrument").ok()?).ok()?;
    let native = key.str_field("native_id").ok()?;
    let id = native.parse::<i64>().ok()?;
    if product != Product::Spot
        || venue.as_str() != "binance"
        || row.str_field("attribution").ok()? != "EXTERNAL"
        || key.str_field("account").ok()? != account.as_str()
        || key.str_field("product").ok()? != product.as_str()
        || key.str_field("venue").ok()? != venue.as_str()
        || key.int_field("native_account_uid").ok()? <= 0
        || key.str_field("native_id_type").ok()? != "ORDER_ID"
        || id <= 0
        || id.to_string() != native
        || locally_bound(&symbol, native)
    {
        return None;
    }
    // A cancel alias and the original ID can point at different ranges.
    // Retain each source separately. Never choose between them.
    let mut aliases = Vec::new();
    for field in ["original_client_id", "current_client_id"] {
        let Ok(client) = row.str_field(field) else {
            continue;
        };
        let hint = lookup(client);
        if hint.bool_field("candidate_only") == Ok(true) {
            aliases.push(
                Json::object()
                    .set("source", Json::str(field))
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
            .set("instrument", Json::str(symbol.as_str()))
            .set("native_id", Json::str(native))
            .set("aliases", Json::array(aliases)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rv2_external_client_candidates_are_scoped_read_only_and_never_local() {
        let account = AccountId::new("fixture").unwrap();
        let venue = VenueId::new("binance").unwrap();
        let key = Json::parse(r#"{"account":"fixture","venue":"binance","product":"SPOT",
            "native_account_uid":17,"native_id_type":"ORDER_ID","native_id":"49","instrument":"BTCUSDT"}"#).unwrap();
        let row = Json::object()
            .set("attribution", Json::str("EXTERNAL"))
            .set("native_key", key.clone())
            .set("original_client_id", Json::str("test-S010000001"))
            .set("current_client_id", Json::str("test-S020000002"));
        let saved = row.clone();
        let view = |r: &Json, product, local| {
            describe(
                r,
                &account,
                &venue,
                product,
                |_, _| local,
                |id| match id {
                    "test-S010000001" | "test-S020000002" => Json::object()
                        .set("candidate_only", Json::Bool(true))
                        .set("echo", Json::str(id)),
                    _ => Json::Null,
                },
            )
        };
        let observed = view(&row, Product::Spot, false).unwrap();
        let aliases = observed.get("aliases").unwrap().as_array().unwrap();
        assert_eq!(observed.str_field("attribution"), Ok("EXTERNAL"));
        assert_eq!(aliases.len(), 2);
        for (alias, source) in aliases
            .iter()
            .zip(["original_client_id", "current_client_id"])
        {
            assert_eq!(alias.str_field("source"), Ok(source));
            assert_eq!(
                alias.get("candidate").unwrap().str_field("echo"),
                row.str_field(source)
            );
        }
        assert_eq!(row, saved);
        assert!(view(&row, Product::Spot, true).is_none());
        assert!(view(&row, Product::Perpetual, false).is_none());
        assert!(view(
            &row.clone().set("attribution", Json::str("LOCAL")),
            Product::Spot,
            false
        )
        .is_none());
        for (field, value) in [
            ("account", "other"),
            ("venue", "other"),
            ("product", "PERP"),
            ("native_id_type", "LIST_ID"),
            ("native_id", "049"),
        ] {
            let other = row
                .clone()
                .set("native_key", key.clone().set(field, Json::str(value)));
            assert!(view(&other, Product::Spot, false).is_none());
        }
        let unknown = row
            .set("original_client_id", Json::Null)
            .set("current_client_id", Json::str("test-1"));
        assert!(view(&unknown, Product::Spot, false).is_none());
    }
}
